//! Unit tests: one group per statement kind, then the fail-closed cases.

use crate::emit::emit_schema;
use crate::names::SqlDialect;
use crate::replay::Replayer;
use serde_json::Value;
use siv_extractor_sdk::{Emitter, ExtractionError};

type Facts = Vec<Value>;

fn replay_with(
    dialect: SqlDialect,
    files: &[(&str, &str)],
) -> Result<(Facts, Replayer), ExtractionError> {
    let mut r = Replayer::new(dialect, dialect.default_schema());
    for (name, sql) in files {
        r.replay_file(name, sql)?;
    }
    let mut e = Emitter::new();
    emit_schema(&r.schema, &mut e)?;
    let mut buf = Vec::new();
    e.write_to(&mut buf).unwrap();
    let facts = String::from_utf8(buf)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    Ok((facts, r))
}

fn pg(sql: &str) -> Facts {
    replay_with(SqlDialect::Postgres, &[("m.sql", sql)])
        .unwrap()
        .0
}

fn pg_files(files: &[(&str, &str)]) -> Facts {
    replay_with(SqlDialect::Postgres, files).unwrap().0
}

fn err_with(dialect: SqlDialect, files: &[(&str, &str)]) -> ExtractionError {
    match replay_with(dialect, files) {
        Ok(_) => panic!("expected an error for {files:?}"),
        Err(e) => e,
    }
}

fn pg_err(sql: &str) -> ExtractionError {
    err_with(SqlDialect::Postgres, &[("m.sql", sql)])
}

fn entity<'a>(facts: &'a Facts, id: &str) -> &'a Value {
    facts
        .iter()
        .find(|f| f["kind"] == "entity" && f["id"] == id)
        .unwrap_or_else(|| panic!("no entity {id}; have {:?}", ids(facts)))
}

fn has(facts: &Facts, id: &str) -> bool {
    facts.iter().any(|f| f["kind"] == "entity" && f["id"] == id)
}

fn ids(facts: &Facts) -> Vec<&str> {
    facts
        .iter()
        .filter(|f| f["kind"] == "entity")
        .map(|f| f["id"].as_str().unwrap())
        .collect()
}

fn attr<'a>(facts: &'a Facts, id: &str, key: &str) -> &'a Value {
    let e = entity(facts, id);
    e["attrs"]
        .get(key)
        .unwrap_or_else(|| panic!("{id} has no attr {key}: {e}"))
}

fn rel(facts: &Facts, name: &str, from: &str) -> Vec<String> {
    let mut v: Vec<String> = facts
        .iter()
        .filter(|f| f["kind"] == "relation" && f["name"] == name && f["from"] == from)
        .flat_map(|f| {
            f["to"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_str().unwrap().to_string())
        })
        .collect();
    v.sort();
    v
}

fn line(facts: &Facts, id: &str) -> u64 {
    entity(facts, id)["line"].as_u64().unwrap()
}

// ---- CREATE TABLE ----

#[test]
fn create_table_columns_types_nullability_defaults() {
    let f = pg("CREATE TABLE t (
        a integer NOT NULL,
        b VARCHAR(255) DEFAULT 'x',
        c numeric(10, 2),
        d serial,
        e uuid GENERATED ALWAYS AS IDENTITY
    );");
    assert_eq!(attr(&f, "sql:public.t", "schema"), "public");
    assert_eq!(attr(&f, "sql:public.t", "name"), "t");
    assert_eq!(attr(&f, "sql:public.t.a", "data_type"), "integer");
    assert_eq!(attr(&f, "sql:public.t.a", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.t.b", "data_type"), "varchar(255)");
    assert_eq!(attr(&f, "sql:public.t.b", "has_default"), true);
    assert_eq!(attr(&f, "sql:public.t.b", "nullable"), true);
    assert_eq!(attr(&f, "sql:public.t.c", "data_type"), "numeric(10,2)");
    assert_eq!(attr(&f, "sql:public.t.c", "has_default"), false);
    // serial and identity columns can be omitted from INSERT
    assert_eq!(attr(&f, "sql:public.t.d", "has_default"), true);
    assert_eq!(attr(&f, "sql:public.t.d", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.t.e", "has_default"), true);
    assert_eq!(
        rel(&f, "sql.Table.columns", "sql:public.t"),
        [
            "sql:public.t.a",
            "sql:public.t.b",
            "sql:public.t.c",
            "sql:public.t.d",
            "sql:public.t.e"
        ]
    );
}

#[test]
fn indexed_comes_from_real_indexes_not_column_names() {
    let f = pg(
        "CREATE TABLE t (id int, org_id int, tenant_id int, other int);
        CREATE INDEX t_tenant ON t (tenant_id, other);",
    );
    // `id`, `org_id` look like keys but nothing indexes them
    assert_eq!(attr(&f, "sql:public.t.id", "indexed"), false);
    assert_eq!(attr(&f, "sql:public.t.org_id", "indexed"), false);
    assert_eq!(attr(&f, "sql:public.t.tenant_id", "indexed"), true);
    // second column of a composite index: not leading
    assert_eq!(attr(&f, "sql:public.t.other", "indexed"), false);
}

#[test]
fn primary_key_inline_and_table_level() {
    let f = pg("CREATE TABLE a (id int PRIMARY KEY, x int);
        CREATE TABLE b (x int, y int, PRIMARY KEY (x, y));");
    assert_eq!(attr(&f, "sql:public.a.id", "primary_key"), true);
    assert_eq!(attr(&f, "sql:public.a.id", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.a.id", "unique"), true);
    assert_eq!(attr(&f, "sql:public.a.id", "indexed"), true);
    assert_eq!(attr(&f, "sql:public.a", "has_primary_key"), true);
    assert_eq!(attr(&f, "sql:public.a#idx:a_pkey", "origin"), "primary_key");
    // composite: both are PK members and not null, only the leading one is indexed/unique-ish
    assert_eq!(attr(&f, "sql:public.b.x", "primary_key"), true);
    assert_eq!(attr(&f, "sql:public.b.y", "primary_key"), true);
    assert_eq!(attr(&f, "sql:public.b.y", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.b.x", "indexed"), true);
    assert_eq!(attr(&f, "sql:public.b.y", "indexed"), false);
    assert_eq!(attr(&f, "sql:public.b.x", "unique"), false);
    assert_eq!(attr(&f, "sql:public.b#idx:b_pkey", "columns"), "x,y");
    assert_eq!(
        rel(&f, "sql.Index.columns", "sql:public.b#idx:b_pkey"),
        ["sql:public.b.x", "sql:public.b.y"]
    );
}

#[test]
fn unique_constraints_inline_named_and_table_level() {
    let f = pg("CREATE TABLE t (
        a int UNIQUE,
        b int CONSTRAINT b_uq UNIQUE,
        c int, d int,
        UNIQUE (c, d)
    );");
    assert_eq!(attr(&f, "sql:public.t#idx:t_a_key", "origin"), "unique");
    assert_eq!(attr(&f, "sql:public.t.a", "unique"), true);
    assert!(has(&f, "sql:public.t#idx:b_uq"));
    assert_eq!(attr(&f, "sql:public.t.b", "unique"), true);
    assert!(has(&f, "sql:public.t#idx:t_c_d_key"));
    assert_eq!(attr(&f, "sql:public.t.c", "unique"), false);
    assert_eq!(attr(&f, "sql:public.t.c", "indexed"), true);
    assert_eq!(attr(&f, "sql:public.t.d", "indexed"), false);
}

#[test]
fn foreign_keys_inline_table_level_and_implicit_target() {
    let f = pg("CREATE TABLE orgs (id int PRIMARY KEY, code text UNIQUE);
        CREATE TABLE users (
            id int PRIMARY KEY,
            org_id int REFERENCES orgs ON DELETE CASCADE,
            org_code text,
            FOREIGN KEY (org_code) REFERENCES orgs (code) ON DELETE SET NULL ON UPDATE RESTRICT,
            boss int,
            CONSTRAINT users_boss_fk FOREIGN KEY (boss) REFERENCES users (id)
        );");
    let fk1 = "sql:public.users#fk:users_org_id_fkey";
    assert_eq!(attr(&f, fk1, "columns"), "org_id");
    assert_eq!(attr(&f, fk1, "ref_table"), "orgs");
    assert_eq!(attr(&f, fk1, "ref_schema"), "public");
    assert_eq!(attr(&f, fk1, "ref_columns"), "id"); // implicit: the primary key
    assert_eq!(attr(&f, fk1, "on_delete"), "CASCADE");
    assert_eq!(attr(&f, fk1, "on_update"), "NO ACTION");
    assert_eq!(
        rel(&f, "sql.ForeignKey.references", fk1),
        ["sql:public.orgs"]
    );
    assert_eq!(
        rel(&f, "sql.ForeignKey.columns", fk1),
        ["sql:public.users.org_id"]
    );
    assert_eq!(
        rel(&f, "sql.ForeignKey.referenced_columns", fk1),
        ["sql:public.orgs.id"]
    );
    let fk2 = "sql:public.users#fk:users_org_code_fkey";
    assert_eq!(attr(&f, fk2, "on_delete"), "SET NULL");
    assert_eq!(attr(&f, fk2, "on_update"), "RESTRICT");
    assert_eq!(attr(&f, fk2, "ref_columns"), "code");
    // named, self-referencing
    let fk3 = "sql:public.users#fk:users_boss_fk";
    assert_eq!(
        rel(&f, "sql.ForeignKey.references", fk3),
        ["sql:public.users"]
    );
    assert_eq!(
        rel(&f, "sql.Table.foreign_keys", "sql:public.users").len(),
        3
    );
}

#[test]
fn foreign_key_indexed_means_an_index_starts_with_exactly_its_columns() {
    let f = pg(
        "CREATE TABLE orgs (id int PRIMARY KEY, code text, UNIQUE (id, code));
        CREATE TABLE t (
            id int PRIMARY KEY,
            a int REFERENCES orgs,          -- no index
            b int REFERENCES orgs,          -- plain index
            c int REFERENCES orgs,          -- only second in an index
            d int REFERENCES orgs,          -- partial index only
            e int REFERENCES orgs,          -- expression index only
            f int, g int,
            FOREIGN KEY (f, g) REFERENCES orgs (id, code),
            h int, i int, j int,
            FOREIGN KEY (h, i) REFERENCES orgs (id, code),
            k int REFERENCES orgs (id)      -- covered by the unique constraint below
        );
        CREATE INDEX t_b ON t (b);
        CREATE INDEX t_xc ON t (a, c);
        CREATE INDEX t_d ON t (d) WHERE d > 0;
        CREATE INDEX t_e ON t (lower(e::text));
        CREATE INDEX t_gf ON t (g, f, a);   -- composite key, reversed order, longer index
        CREATE INDEX t_h ON t (h);          -- only the first column of (h, i)
        CREATE INDEX t_ihj ON t (i, j, h);  -- prefix (i, j) is not {h, i}
        ALTER TABLE t ADD CONSTRAINT t_k_key UNIQUE (k);",
    );
    let ix = |fk: &str| attr(&f, &format!("sql:public.t#fk:{fk}"), "indexed").clone();
    assert_eq!(ix("t_a_fkey"), true); // first column of t_xc
    assert_eq!(ix("t_b_fkey"), true);
    assert_eq!(ix("t_c_fkey"), false);
    assert_eq!(ix("t_d_fkey"), false);
    assert_eq!(ix("t_e_fkey"), false);
    assert_eq!(ix("t_f_g_fkey"), true);
    assert_eq!(ix("t_h_i_fkey"), false);
    assert_eq!(ix("t_k_fkey"), true);
}

#[test]
fn every_relation_is_emitted_under_its_qualified_schema_name() {
    let f = pg("CREATE TABLE a (id int PRIMARY KEY);
        CREATE TABLE b (id int PRIMARY KEY, a_id int REFERENCES a);
        CREATE INDEX b_a ON b (a_id);
        ALTER TABLE b ENABLE ROW LEVEL SECURITY;
        CREATE POLICY p ON b USING (true);");
    let mut names: Vec<&str> = f
        .iter()
        .filter(|x| x["kind"] == "relation")
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    names.sort();
    names.dedup();
    assert_eq!(
        names,
        [
            "sql.ForeignKey.columns",
            "sql.ForeignKey.referenced_columns",
            "sql.ForeignKey.references",
            "sql.Index.columns",
            "sql.Table.columns",
            "sql.Table.foreign_keys",
            "sql.Table.indexes",
            "sql.Table.policies",
        ]
    );
}

#[test]
fn if_not_exists_keeps_the_first_definition() {
    let f = pg("CREATE TABLE t (a int);
        CREATE TABLE IF NOT EXISTS t (b int);");
    assert!(has(&f, "sql:public.t.a"));
    assert!(!has(&f, "sql:public.t.b"));
}

#[test]
fn temporary_tables_are_not_extracted_and_can_be_dropped() {
    let f = pg("CREATE TEMP TABLE scratch (a int);
        CREATE TABLE real_t (a int);
        ALTER TABLE scratch ADD COLUMN b int;
        DROP TABLE scratch;");
    assert_eq!(ids(&f).iter().filter(|i| i.contains("scratch")).count(), 0);
    assert!(has(&f, "sql:public.real_t"));
    // after the DROP the name is free again
    assert_eq!(pg("CREATE TEMP TABLE s (a int); DROP TABLE s;").len(), 1);
    // ...and an unknown table is an error again
    assert!(
        pg_err("CREATE TEMP TABLE s (a int); DROP TABLE s; DROP TABLE s;")
            .message
            .contains("does not exist")
    );
}

// ---- ALTER TABLE ----

#[test]
fn alter_add_drop_rename_column() {
    let f = pg_files(&[
        (
            "001.sql",
            "CREATE TABLE t (a int, b int);\nCREATE INDEX ix_b ON t (b);",
        ),
        (
            "002.sql",
            "ALTER TABLE t ADD COLUMN c text NOT NULL DEFAULT 'x', ADD COLUMN IF NOT EXISTS a int;
             ALTER TABLE t RENAME COLUMN a TO a2;
             ALTER TABLE t DROP COLUMN b;",
        ),
    ]);
    assert!(!has(&f, "sql:public.t.a"));
    assert!(has(&f, "sql:public.t.a2"));
    assert!(!has(&f, "sql:public.t.b"));
    // dropping b removed the index that contained it
    assert!(!has(&f, "sql:public.t#idx:ix_b"));
    assert_eq!(attr(&f, "sql:public.t.c", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.t.c", "has_default"), true);
    // the file/line of the statement that last defined the column
    assert_eq!(entity(&f, "sql:public.t.c")["source_file"], "002.sql");
    assert_eq!(line(&f, "sql:public.t.c"), 1);
    assert_eq!(entity(&f, "sql:public.t.a2")["source_file"], "002.sql");
    assert_eq!(line(&f, "sql:public.t.a2"), 2);
    // untouched table keeps its CREATE location
    assert_eq!(entity(&f, "sql:public.t")["source_file"], "001.sql");
}

#[test]
fn renaming_a_column_keeps_its_indexes_and_foreign_keys() {
    let f = pg("CREATE TABLE p (id int PRIMARY KEY);
        CREATE TABLE c (pid int REFERENCES p(id), x int);
        CREATE INDEX c_pid ON c (pid);
        ALTER TABLE c RENAME COLUMN pid TO parent_id;
        ALTER TABLE p RENAME COLUMN id TO key;");
    assert_eq!(attr(&f, "sql:public.c.parent_id", "indexed"), true);
    assert_eq!(attr(&f, "sql:public.c#idx:c_pid", "columns"), "parent_id");
    // synthesized names do not change on rename (as in Postgres)
    let fk = "sql:public.c#fk:c_pid_fkey";
    assert_eq!(attr(&f, fk, "columns"), "parent_id");
    assert_eq!(attr(&f, fk, "ref_columns"), "key");
}

#[test]
fn alter_rename_table_moves_ids_and_foreign_keys_follow() {
    let f = pg("CREATE TABLE a (id int PRIMARY KEY);
        CREATE TABLE b (aid int REFERENCES a);
        ALTER TABLE a RENAME TO a2;");
    assert!(!has(&f, "sql:public.a"));
    assert!(has(&f, "sql:public.a2.id"));
    assert_eq!(attr(&f, "sql:public.b#fk:b_aid_fkey", "ref_table"), "a2");
    assert_eq!(
        rel(
            &f,
            "sql.ForeignKey.references",
            "sql:public.b#fk:b_aid_fkey"
        ),
        ["sql:public.a2"]
    );
}

#[test]
fn alter_column_type_nullability_default() {
    let f = pg("CREATE TABLE t (a int, b text NOT NULL DEFAULT 'x', c int);
        ALTER TABLE t ALTER COLUMN a SET NOT NULL;
        ALTER TABLE t ALTER COLUMN b DROP NOT NULL;
        ALTER TABLE t ALTER COLUMN b DROP DEFAULT;
        ALTER TABLE t ALTER COLUMN c SET DEFAULT 5;
        ALTER TABLE t ALTER COLUMN c TYPE bigint USING c::bigint;");
    assert_eq!(attr(&f, "sql:public.t.a", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.t.b", "nullable"), true);
    assert_eq!(attr(&f, "sql:public.t.b", "has_default"), false);
    assert_eq!(attr(&f, "sql:public.t.c", "has_default"), true);
    assert_eq!(attr(&f, "sql:public.t.c", "data_type"), "bigint");
}

#[test]
fn alter_add_and_drop_constraints() {
    let f = pg("CREATE TABLE o (id int PRIMARY KEY);
        CREATE TABLE t (a int, b int, c int);
        ALTER TABLE t ADD CONSTRAINT t_pk PRIMARY KEY (a);
        ALTER TABLE t ADD CONSTRAINT t_b_uq UNIQUE (b);
        ALTER TABLE t ADD CONSTRAINT t_c_fk FOREIGN KEY (c) REFERENCES o (id);
        ALTER TABLE t ADD CONSTRAINT t_chk CHECK (a > 0);
        ALTER TABLE t DROP CONSTRAINT t_b_uq;
        ALTER TABLE t DROP CONSTRAINT t_chk;");
    assert_eq!(attr(&f, "sql:public.t.a", "primary_key"), true);
    assert_eq!(attr(&f, "sql:public.t.a", "nullable"), false);
    assert!(!has(&f, "sql:public.t#idx:t_b_uq"));
    assert_eq!(attr(&f, "sql:public.t.b", "unique"), false);
    assert!(has(&f, "sql:public.t#fk:t_c_fk"));
    // DROP CONSTRAINT of an FK
    let f = pg("CREATE TABLE o (id int PRIMARY KEY);
        CREATE TABLE t (c int CONSTRAINT fk REFERENCES o);
        ALTER TABLE t DROP CONSTRAINT fk;");
    assert!(!has(&f, "sql:public.t#fk:fk"));
    // dropping the primary key keeps NOT NULL (as Postgres does)
    let f = pg("CREATE TABLE t (a int PRIMARY KEY);
        ALTER TABLE t DROP CONSTRAINT t_pkey;");
    assert_eq!(attr(&f, "sql:public.t", "has_primary_key"), false);
    assert_eq!(attr(&f, "sql:public.t.a", "nullable"), false);
    assert_eq!(attr(&f, "sql:public.t.a", "indexed"), false);
}

#[test]
fn add_constraint_using_index_promotes_it() {
    let f = pg("CREATE TABLE t (a int, b int);
        CREATE UNIQUE INDEX t_a_idx ON t (a);
        ALTER TABLE t ADD CONSTRAINT t_a_uq UNIQUE USING INDEX t_a_idx;");
    assert!(!has(&f, "sql:public.t#idx:t_a_idx"));
    assert_eq!(attr(&f, "sql:public.t#idx:t_a_uq", "origin"), "unique");
}

#[test]
fn drop_column_cascade_and_dependents() {
    // a plain drop of a referenced column is an error (as in Postgres) ...
    let e = pg_err(
        "CREATE TABLE p (id int PRIMARY KEY, x int UNIQUE);
        CREATE TABLE c (px int REFERENCES p (x));
        ALTER TABLE p DROP COLUMN x;",
    );
    assert!(e.message.contains("depends on it"), "{}", e.message);
    assert_eq!((e.file.as_deref(), e.line), (Some("m.sql"), Some(3)));
    // ... and CASCADE drops the dependent foreign key
    let f = pg("CREATE TABLE p (id int PRIMARY KEY, x int UNIQUE);
        CREATE TABLE c (px int REFERENCES p (x));
        ALTER TABLE p DROP COLUMN x CASCADE;");
    assert!(!has(&f, "sql:public.c#fk:c_px_fkey"));
    assert!(!has(&f, "sql:public.p.x"));
}

#[test]
fn drop_table_variants() {
    let f = pg("CREATE TABLE a (id int PRIMARY KEY);
        CREATE TABLE b (id int);
        CREATE TABLE c (id int);
        DROP TABLE IF EXISTS never, b;
        DROP TABLE c CASCADE;");
    assert!(has(&f, "sql:public.a"));
    assert!(!has(&f, "sql:public.b"));
    assert!(!has(&f, "sql:public.c"));
    let e = pg_err(
        "CREATE TABLE a (id int PRIMARY KEY);
        CREATE TABLE b (a int REFERENCES a);
        DROP TABLE a;",
    );
    assert!(e.message.contains("cannot drop table"), "{}", e.message);
    let f = pg("CREATE TABLE a (id int PRIMARY KEY);
        CREATE TABLE b (a int REFERENCES a);
        DROP TABLE a CASCADE;");
    assert!(has(&f, "sql:public.b"));
    assert!(!has(&f, "sql:public.b#fk:b_a_fkey"));
}

// ---- indexes ----

#[test]
fn create_index_variants_and_drop() {
    let f = pg("CREATE TABLE t (a int, b text, c int, d int);
        CREATE INDEX ix_ab ON t (a, b);
        CREATE UNIQUE INDEX ix_c ON t USING hash (c);
        CREATE INDEX ix_part ON t (d) WHERE d > 0;
        CREATE INDEX ix_expr ON t (lower(b), a);
        CREATE INDEX ON t (c, a);
        CREATE INDEX IF NOT EXISTS ix_ab ON t (b);
        CREATE INDEX ix_drop ON t (d);
        DROP INDEX ix_drop;
        DROP INDEX IF EXISTS ix_nothing;");
    assert_eq!(attr(&f, "sql:public.t#idx:ix_ab", "columns"), "a,b");
    assert_eq!(attr(&f, "sql:public.t#idx:ix_ab", "unique"), false);
    assert_eq!(attr(&f, "sql:public.t#idx:ix_c", "unique"), true);
    assert_eq!(attr(&f, "sql:public.t#idx:ix_c", "method"), "hash");
    assert_eq!(attr(&f, "sql:public.t#idx:ix_part", "partial"), true);
    assert_eq!(
        attr(&f, "sql:public.t#idx:ix_expr", "has_expressions"),
        true
    );
    assert_eq!(attr(&f, "sql:public.t#idx:ix_expr", "columns"), "a");
    assert!(has(&f, "sql:public.t#idx:t_c_a_idx")); // synthesized, no file:line in it
    assert!(!has(&f, "sql:public.t#idx:ix_drop"));
    // IF NOT EXISTS left the first ix_ab alone
    assert_eq!(attr(&f, "sql:public.t#idx:ix_ab", "columns"), "a,b");
    // partial and expression-led indexes do not make a column `indexed`
    assert_eq!(attr(&f, "sql:public.t.d", "indexed"), false);
    assert_eq!(attr(&f, "sql:public.t.b", "indexed"), false);
    assert_eq!(attr(&f, "sql:public.t.a", "indexed"), true);
    // single-column unique non-partial index makes the column unique
    assert_eq!(attr(&f, "sql:public.t.c", "unique"), true);
    assert_eq!(
        rel(&f, "sql.Index.columns", "sql:public.t#idx:ix_ab"),
        ["sql:public.t.a", "sql:public.t.b"]
    );
}

#[test]
fn rename_index_and_drop_constraint_index_errors() {
    let f = pg("CREATE TABLE t (a int);
        CREATE INDEX ix ON t (a);
        ALTER INDEX ix RENAME TO ix2;");
    assert!(has(&f, "sql:public.t#idx:ix2") && !has(&f, "sql:public.t#idx:ix"));
    let e = pg_err("CREATE TABLE t (a int PRIMARY KEY); DROP INDEX t_pkey;");
    assert!(
        e.message.contains("backs a primary_key constraint"),
        "{}",
        e.message
    );
    assert!(
        pg_err("CREATE TABLE t (a int); CREATE INDEX i ON t (a); CREATE INDEX i ON t (a);")
            .message
            .contains("already exists")
    );
}

// ---- policies and RLS ----

#[test]
fn row_level_security_and_policies() {
    let f = pg_files(&[
        (
            "001.sql",
            "CREATE TABLE t (id int, org int);
             ALTER TABLE t ENABLE ROW LEVEL SECURITY;
             ALTER TABLE t FORCE ROW LEVEL SECURITY;
             CREATE POLICY p_all ON t USING (org = 1);
             CREATE POLICY p_sel ON t AS RESTRICTIVE FOR SELECT TO app, reader USING (org = 2);
             CREATE POLICY p_ins ON t FOR INSERT WITH CHECK (org = 3);
             CREATE POLICY p_gone ON t USING (true);",
        ),
        (
            "002.sql",
            "ALTER POLICY p_all ON t USING (org = 10) WITH CHECK (org = 11);
             ALTER POLICY p_sel ON t RENAME TO p_sel2;
             DROP POLICY p_gone ON t;
             DROP POLICY IF EXISTS p_gone ON t;
             ALTER TABLE t NO FORCE ROW LEVEL SECURITY;",
        ),
    ]);
    assert_eq!(attr(&f, "sql:public.t", "rls_enabled"), true);
    assert_eq!(attr(&f, "sql:public.t", "rls_forced"), false);
    let p = "sql:public.t#policy:p_all";
    assert_eq!(attr(&f, p, "command"), "ALL");
    assert_eq!(attr(&f, p, "roles"), "public");
    assert_eq!(attr(&f, p, "permissive"), true);
    assert_eq!(attr(&f, p, "using_expr"), "org = 10");
    assert_eq!(attr(&f, p, "check_expr"), "org = 11");
    assert_eq!(entity(&f, p)["source_file"], "002.sql");
    let s = "sql:public.t#policy:p_sel2";
    assert_eq!(attr(&f, s, "command"), "SELECT");
    assert_eq!(attr(&f, s, "roles"), "app,reader");
    assert_eq!(attr(&f, s, "permissive"), false);
    assert_eq!(attr(&f, "sql:public.t#policy:p_ins", "command"), "INSERT");
    assert!(!has(&f, "sql:public.t#policy:p_gone"));
    assert!(!has(&f, "sql:public.t#policy:p_sel"));
    assert_eq!(rel(&f, "sql.Table.policies", "sql:public.t").len(), 3);
    // RLS off again
    let f = pg(
        "CREATE TABLE t (a int); ALTER TABLE t ENABLE ROW LEVEL SECURITY;
        ALTER TABLE t DISABLE ROW LEVEL SECURITY;",
    );
    assert_eq!(attr(&f, "sql:public.t", "rls_enabled"), false);
}

// ---- names, schemas, search_path ----

#[test]
fn postgres_identifier_case_rules() {
    let f = pg("CREATE TABLE Users (Id int, \"Name\" text);
        CREATE TABLE \"Users\" (x int);
        ALTER TABLE USERS ADD COLUMN Email text;");
    assert!(has(&f, "sql:public.users.id"));
    assert!(has(&f, "sql:public.users.Name"));
    assert!(has(&f, "sql:public.users.email"));
    // the quoted "Users" is a different table
    assert!(has(&f, "sql:public.Users.x"));
    assert_eq!(attr(&f, "sql:public.Users", "name"), "Users");
    // "Name" is quoted: unquoted `name` does not match it
    assert!(
        pg_err("CREATE TABLE t (\"Name\" int); ALTER TABLE t DROP COLUMN name;")
            .message
            .contains("column name does not exist")
    );
}

#[test]
fn schema_qualified_names_and_drop_schema() {
    let f = pg("CREATE TABLE a.t (x int);
        CREATE TABLE b.t (y int);
        CREATE TABLE public.t (z int);
        ALTER TABLE a.t ADD COLUMN w int;
        DROP SCHEMA b CASCADE;");
    assert!(has(&f, "sql:a.t.x") && has(&f, "sql:a.t.w"));
    assert!(!has(&f, "sql:b.t"));
    assert!(has(&f, "sql:public.t.z"));
    assert_eq!(attr(&f, "sql:a.t", "schema"), "a");
    assert!(
        pg_err("CREATE TABLE b.t (y int); DROP SCHEMA b;")
            .message
            .contains("still contains table t")
    );
    let f = pg("CREATE TABLE a.t (x int); ALTER SCHEMA a RENAME TO c;");
    assert!(has(&f, "sql:c.t.x") && !has(&f, "sql:a.t"));
}

#[test]
fn search_path_decides_where_unqualified_names_live() {
    let f = pg("SET search_path TO app, public;
        CREATE TABLE t (a int);
        ALTER TABLE t ADD COLUMN b int;
        CREATE TABLE public.u (a int);
        ALTER TABLE u ADD COLUMN c int;");
    assert!(has(&f, "sql:app.t.b"));
    assert!(!has(&f, "sql:public.t"));
    assert!(
        has(&f, "sql:public.u.c"),
        "unqualified u resolves along the path"
    );
    // pg_dump style, with a quoted entry and $user skipped
    let f = pg("SELECT pg_catalog.set_config('search_path', '', false);
        CREATE TABLE s.t (a int);");
    assert!(has(&f, "sql:s.t"));
    assert!(
        pg_err("SELECT pg_catalog.set_config('search_path', '', false); CREATE TABLE t (a int);")
            .message
            .contains("search_path is empty")
    );
    let f = pg("SET search_path = \"$user\", \"MySchema\"; CREATE TABLE t (a int);");
    assert!(has(&f, "sql:MySchema.t"));
    // DEFAULT / RESET go back
    let f = pg("SET search_path = x; RESET search_path; CREATE TABLE t (a int);");
    assert!(has(&f, "sql:public.t"));
}

#[test]
fn search_path_resets_per_file_and_set_local_ends_at_commit() {
    let f = pg_files(&[
        ("001.sql", "SET search_path = app; CREATE TABLE t (a int);"),
        ("002.sql", "CREATE TABLE u (a int);"),
    ]);
    assert!(has(&f, "sql:app.t") && has(&f, "sql:public.u"));
    let f = pg(
        "BEGIN; SET LOCAL search_path = app; CREATE TABLE t (a int); COMMIT;
        CREATE TABLE u (a int);",
    );
    assert!(has(&f, "sql:app.t") && has(&f, "sql:public.u"));
}

#[test]
fn unqualified_lookup_in_the_wrong_schema_is_an_error() {
    let e = pg_err("CREATE TABLE a.t (x int); ALTER TABLE t ADD COLUMN y int;");
    assert!(
        e.message.contains("table t does not exist"),
        "{}",
        e.message
    );
    assert!(e.message.contains("search_path: public"), "{}", e.message);
}

// ---- skipped statements ----

#[test]
fn statements_that_do_not_change_the_schema_are_skipped() {
    let f = pg("CREATE TABLE t (a int);
        BEGIN;
        INSERT INTO t VALUES (1);
        UPDATE t SET a = 2;
        DELETE FROM t;
        SELECT * FROM t;
        GRANT SELECT ON t TO app;
        REVOKE ALL ON t FROM app;
        COMMENT ON TABLE t IS 'x; DROP TABLE t';
        SET statement_timeout = 0;
        SET client_min_messages TO warning;
        CREATE EXTENSION IF NOT EXISTS pgcrypto;
        CREATE TYPE mood AS ENUM ('a', 'b');
        CREATE SEQUENCE s;
        CREATE VIEW v AS SELECT a FROM t;
        CREATE FUNCTION f() RETURNS void AS $$ BEGIN DROP TABLE t; CREATE TABLE ghost (x int); END; $$ LANGUAGE plpgsql;
        CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();
        ALTER TABLE t OWNER TO me;
        ALTER TABLE t DISABLE TRIGGER ALL;
        TRUNCATE t;
        COMMIT;");
    assert_eq!(ids(&f), ["sql:public.t", "sql:public.t.a"]);
}

#[test]
fn do_blocks_are_opaque() {
    let f = pg("CREATE TABLE t (a int);
        DO $$ BEGIN ALTER TABLE t DROP COLUMN a; END $$;");
    assert!(has(&f, "sql:public.t.a"));
}

#[test]
fn semicolons_inside_strings_comments_and_dollar_quotes_do_not_split() {
    let f = pg("-- a; comment
        /* block; /* nested; */ still comment; */
        CREATE TABLE t (a text DEFAULT 'it''s; here', b int);
        INSERT INTO t (a) VALUES ($tag$ ; DROP TABLE t; $tag$);");
    assert!(has(&f, "sql:public.t.b"));
    assert_eq!(attr(&f, "sql:public.t.a", "has_default"), true);
}

// ---- determinism, IDs ----

#[test]
fn ids_do_not_depend_on_lines_files_or_formatting() {
    let a = pg_files(&[(
        "001.sql",
        "CREATE TABLE t (a int UNIQUE, b int REFERENCES t (a), UNIQUE (a, b));
         CREATE INDEX ON t (b);",
    )]);
    let b = pg_files(&[(
        "zzz/other_name.sql",
        "\n\n-- moved\nCREATE TABLE\n  t (\n a int UNIQUE,\n\n b int REFERENCES t (a),\n UNIQUE (a, b)\n);\n\n\nCREATE INDEX ON t (b);",
    )]);
    assert_eq!(ids(&a), ids(&b));
    assert!(has(&a, "sql:public.t#idx:t_a_key"));
    assert!(has(&a, "sql:public.t#idx:t_a_b_key"));
    assert!(has(&a, "sql:public.t#idx:t_b_idx"));
    assert!(has(&a, "sql:public.t#fk:t_b_fkey"));
    for id in ids(&a) {
        assert!(!id.contains("m.sql") && !id.contains("001"), "{id}");
        assert_eq!(entity(&a, id)["attrs"], entity(&b, id)["attrs"], "{id}");
    }
}

#[test]
fn identical_input_gives_identical_output() {
    let sql = "CREATE TABLE t (a int PRIMARY KEY, b int); CREATE INDEX ON t (b);";
    assert_eq!(pg(sql), pg(sql));
}

#[test]
fn lines_are_real_statement_and_column_lines() {
    let f = pg("-- header

CREATE TABLE t (
    a int,
    b int
);

ALTER TABLE t
    ADD COLUMN c int;
CREATE INDEX ix ON t (a);
");
    assert_eq!(line(&f, "sql:public.t"), 3);
    assert_eq!(line(&f, "sql:public.t.a"), 4);
    assert_eq!(line(&f, "sql:public.t.b"), 5);
    assert_eq!(line(&f, "sql:public.t.c"), 9);
    assert_eq!(line(&f, "sql:public.t#idx:ix"), 10);
}

// ---- dialects ----

fn mysql(sql: &str) -> Facts {
    replay_with(SqlDialect::MySql, &[("m.sql", sql)]).unwrap().0
}

#[test]
fn mysql_backticks_keys_and_case_rules() {
    let f = mysql(
        "CREATE TABLE `Users` (
            `Id` INT NOT NULL AUTO_INCREMENT,
            email VARCHAR(100),
            org INT,
            PRIMARY KEY (`Id`),
            UNIQUE KEY uq_email (email),
            KEY ix_org (org),
            CONSTRAINT fk_org FOREIGN KEY (org) REFERENCES orgs (id)
        ) ENGINE=InnoDB;"
            .replace(
                "CONSTRAINT fk_org FOREIGN KEY (org) REFERENCES orgs (id)",
                "KEY ix_org2 (email(10))",
            )
            .as_str(),
    );
    // tables are case-sensitive, columns keep spelling but compare case-insensitively
    assert!(has(&f, "sql:default.Users"));
    assert!(has(&f, "sql:default.Users.id"));
    assert_eq!(attr(&f, "sql:default.Users.id", "name"), "Id");
    assert_eq!(attr(&f, "sql:default.Users.id", "has_default"), true);
    assert_eq!(attr(&f, "sql:default.Users.id", "primary_key"), true);
    assert_eq!(attr(&f, "sql:default.Users.email", "unique"), true);
    assert_eq!(attr(&f, "sql:default.Users.org", "indexed"), true);
    assert_eq!(
        attr(&f, "sql:default.Users#idx:ix_org2", "columns"),
        "email"
    );
    // CHANGE / MODIFY
    let f = mysql(
        "CREATE TABLE t (a INT NOT NULL, b INT);
         ALTER TABLE t CHANGE COLUMN a a2 BIGINT NULL DEFAULT 1;
         ALTER TABLE t MODIFY b VARCHAR(5) NOT NULL;",
    );
    assert!(has(&f, "sql:default.t.a2") && !has(&f, "sql:default.t.a"));
    assert_eq!(attr(&f, "sql:default.t.a2", "nullable"), true);
    assert_eq!(attr(&f, "sql:default.t.a2", "data_type"), "bigint");
    assert_eq!(attr(&f, "sql:default.t.b", "nullable"), false);
    // USE selects the schema; DROP INDEX ... ON; RENAME TABLE
    let f = mysql(
        "USE shop; CREATE TABLE t (a INT, KEY ix (a)); DROP INDEX ix ON t; RENAME TABLE t TO t2;",
    );
    assert!(has(&f, "sql:shop.t2.a"));
    assert!(!ids(&f).iter().any(|i| i.contains("#idx")));
    // MySQL table names are case-sensitive here
    assert!(
        err_with(
            SqlDialect::MySql,
            &[("m.sql", "CREATE TABLE t (a INT); DROP TABLE T;")]
        )
        .message
        .contains("does not exist")
    );
}

#[test]
fn sqlite_is_case_insensitive_and_integer_primary_key_is_not_null() {
    let (f, _) = replay_with(
        SqlDialect::Sqlite,
        &[(
            "m.sql",
            "CREATE TABLE Users (id INTEGER PRIMARY KEY AUTOINCREMENT, code TEXT PRIMARY KEY2, n INT);"
                .replace("PRIMARY KEY2", "UNIQUE")
                .as_str(),
        )],
    )
    .unwrap();
    assert!(has(&f, "sql:main.users"));
    assert_eq!(attr(&f, "sql:main.users", "name"), "Users");
    assert_eq!(attr(&f, "sql:main.users.id", "nullable"), false);
    assert_eq!(attr(&f, "sql:main.users.id", "has_default"), true);
    // SQLite quirk: a non-INTEGER primary key column may hold NULL
    let (f, _) = replay_with(
        SqlDialect::Sqlite,
        &[("m.sql", "CREATE TABLE t (code TEXT PRIMARY KEY);")],
    )
    .unwrap();
    assert_eq!(attr(&f, "sql:main.t.code", "nullable"), true);
    assert_eq!(attr(&f, "sql:main.t.code", "primary_key"), true);
    // case-insensitive lookup
    let (f, _) = replay_with(
        SqlDialect::Sqlite,
        &[(
            "m.sql",
            "CREATE TABLE t (A INT); ALTER TABLE T ADD COLUMN b INT; CREATE INDEX i ON t (a);",
        )],
    )
    .unwrap();
    assert_eq!(attr(&f, "sql:main.t.a", "indexed"), true);
}

#[test]
fn generic_dialect_parses_standard_ddl() {
    let (f, _) = replay_with(
        SqlDialect::Generic,
        &[(
            "m.sql",
            "CREATE TABLE t (a INT PRIMARY KEY, b TEXT); CREATE INDEX ix ON t (b);",
        )],
    )
    .unwrap();
    assert_eq!(attr(&f, "sql:default.t.b", "indexed"), true);
}

#[test]
fn custom_default_schema() {
    let mut r = Replayer::new(SqlDialect::Postgres, "app");
    r.replay_file("m.sql", "CREATE TABLE t (a int);").unwrap();
    let mut e = Emitter::new();
    emit_schema(&r.schema, &mut e).unwrap();
    assert_eq!(e.entity_count(), 2);
}

// ---- fail closed ----

#[test]
fn parse_error_names_file_and_line() {
    let e = err_with(
        SqlDialect::Postgres,
        &[
            ("001.sql", "CREATE TABLE a (x int);"),
            (
                "002.sql",
                "CREATE TABLE b (x int);\n\nCREATE TABLE c (x int,, y int);\n",
            ),
        ],
    );
    assert_eq!(e.file.as_deref(), Some("002.sql"));
    assert_eq!(e.line, Some(3));
    assert!(e.message.starts_with("cannot parse SQL"), "{}", e.message);
    assert!(e.to_string().starts_with("error: 002.sql:3: "), "{e}");
}

#[test]
fn unterminated_input_and_missing_delimiters_are_errors() {
    assert!(
        pg_err("CREATE TABLE a (x int")
            .message
            .contains("cannot parse SQL")
    );
    let e = pg_err("CREATE TABLE a (x int)\nCREATE TABLE b (y int);");
    assert_eq!(e.line, Some(2));
    assert!(
        pg_err("SELECT 'unterminated;")
            .message
            .contains("cannot parse SQL")
    );
}

#[test]
fn unknown_table_or_column_is_an_error_with_location() {
    let e = err_with(
        SqlDialect::Postgres,
        &[
            ("001.sql", "CREATE TABLE t (a int);"),
            ("002.sql", "\nALTER TABLE nope ADD COLUMN b int;"),
        ],
    );
    assert_eq!((e.file.as_deref(), e.line), (Some("002.sql"), Some(2)));
    assert!(
        e.message.contains("table nope does not exist"),
        "{}",
        e.message
    );
    for (sql, needle) in [
        (
            "CREATE TABLE t (a int); CREATE INDEX i ON t (zzz);",
            "column zzz does not exist in table public.t",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t DROP COLUMN zzz;",
            "column zzz does not exist",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t RENAME COLUMN zzz TO y;",
            "column zzz does not exist",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t ALTER COLUMN zzz SET NOT NULL;",
            "column zzz does not exist",
        ),
        (
            "CREATE TABLE t (a int, UNIQUE (zzz));",
            "column zzz does not exist",
        ),
        (
            "CREATE TABLE t (a int REFERENCES nope);",
            "references table nope, which does not exist",
        ),
        (
            "CREATE TABLE o (id int PRIMARY KEY); CREATE TABLE t (a int REFERENCES o (zzz));",
            "column zzz does not exist in table public.o",
        ),
        (
            "CREATE TABLE t (a int); DROP TABLE nope;",
            "table nope does not exist",
        ),
        (
            "CREATE TABLE t (a int); DROP INDEX nope;",
            "index nope does not exist",
        ),
        (
            "CREATE TABLE t (a int); CREATE POLICY p ON nope USING (true);",
            "table nope does not exist",
        ),
        (
            "CREATE TABLE t (a int); DROP POLICY p ON t;",
            "policy p for table public.t does not exist",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t DROP CONSTRAINT nope;",
            "constraint nope does not exist",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t ENABLE ROW LEVEL SECURITY; CREATE INDEX i ON nope (a);",
            "table nope does not exist",
        ),
    ] {
        let e = pg_err(sql);
        assert!(e.message.contains(needle), "{sql}: {}", e.message);
        assert_eq!(e.file.as_deref(), Some("m.sql"));
        assert!(e.line.is_some());
    }
}

#[test]
fn contradictory_statements_are_errors() {
    for (sql, needle) in [
        (
            "CREATE TABLE t (a int); CREATE TABLE t (b int);",
            "already exists",
        ),
        (
            "CREATE TABLE t (a int, a text);",
            "column a of table public.t already exists",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t ADD COLUMN a int;",
            "already exists",
        ),
        (
            "CREATE TABLE t (a int PRIMARY KEY, b int PRIMARY KEY);",
            "multiple primary keys",
        ),
        (
            "CREATE TABLE t (a int); CREATE POLICY p ON t USING (true); CREATE POLICY p ON t USING (true);",
            "policy p for table public.t already exists",
        ),
        (
            "CREATE TABLE a (x int); CREATE TABLE b (y int REFERENCES a (x));",
            "no unique constraint on (x)",
        ),
        (
            "CREATE TABLE a (x int); CREATE TABLE b (y int REFERENCES a);",
            "has no primary key",
        ),
        (
            "CREATE TABLE a (x int PRIMARY KEY, y int); CREATE TABLE b (p int, q int, FOREIGN KEY (p, q) REFERENCES a (x));",
            "foreign key has 2 column(s) but references 1",
        ),
    ] {
        let e = pg_err(sql);
        assert!(e.message.contains(needle), "{sql}: {}", e.message);
    }
}

#[test]
fn unmodelled_schema_changes_are_errors_not_skips() {
    for (sql, needle) in [
        (
            "CREATE TABLE t (a int); CREATE TABLE u (LIKE t);",
            "LIKE is not modelled",
        ),
        (
            "CREATE TABLE t (a int); CREATE TABLE u AS SELECT * FROM t;",
            "AS SELECT is not modelled",
        ),
        (
            "CREATE TABLE p (a int); CREATE TABLE c () INHERITS (p);",
            "INHERITS is not modelled",
        ),
        (
            "CREATE TABLE p (a int) PARTITION BY RANGE (a); CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (2);",
            "PARTITION OF is not modelled",
        ),
        (
            "CREATE TABLE p (a int); SELECT * INTO q FROM p;",
            "creates a table whose columns are not modelled",
        ),
        (
            "CREATE TABLE t (a int); ALTER TABLE t ATTACH PARTITION c FOR VALUES IN (1);",
            "unsupported ALTER TABLE operation",
        ),
        ("CREATE TABLE t (a int); ROLLBACK;", "ROLLBACK discards"),
        (
            "CREATE TABLE t (a int); ALTER TABLE t ALTER COLUMN a SET STATISTICS 100;",
            "cannot parse SQL",
        ),
        (
            "CREATE FOREIGN TABLE ft (a int) SERVER s;",
            "unsupported statement",
        ),
        (
            "CREATE TABLE a.b.c (x int);",
            "only `name` and `schema.name` are modelled",
        ),
        (
            "CREATE TABLE t (a int); ALTER SCHEMA public SET (x = 1);",
            "",
        ),
    ] {
        let r = replay_with(SqlDialect::Postgres, &[("m.sql", sql)]);
        let e = r.err().unwrap_or_else(|| panic!("{sql} did not fail"));
        assert!(e.message.contains(needle), "{sql}: {}", e.message);
        assert!(e.line.is_some() && e.file.is_some(), "{sql}: {e}");
    }
}

#[test]
fn create_virtual_table_in_sqlite_is_an_error() {
    let e = err_with(
        SqlDialect::Sqlite,
        &[("m.sql", "CREATE VIRTUAL TABLE docs USING fts5(body);")],
    );
    assert!(e.message.contains("unsupported statement"), "{}", e.message);
}

#[test]
fn error_lines_point_at_the_statement_start() {
    let e = pg_err("CREATE TABLE t (a int);\n\nALTER TABLE t\n  DROP COLUMN\n  zzz;");
    assert_eq!(e.line, Some(3));
}

#[test]
fn utf8_bom_and_crlf_are_accepted() {
    let f = pg("\u{feff}CREATE TABLE t (\r\n  a int\r\n);\r\nCREATE INDEX i ON t (a);\r\n");
    assert_eq!(line(&f, "sql:public.t#idx:i"), 4);
}

#[test]
fn foreign_keys_resolve_after_the_whole_create_table() {
    // self-reference to a column declared later and to a key constraint listed later
    let f = pg("CREATE TABLE t (
        a int REFERENCES t (b),
        c int,
        FOREIGN KEY (c) REFERENCES t (d),
        b int UNIQUE,
        d int,
        UNIQUE (d)
    );");
    assert!(has(&f, "sql:public.t#fk:t_a_fkey"));
    assert!(has(&f, "sql:public.t#fk:t_c_fkey"));
}

#[test]
fn table_level_mysql_keys_are_ordinary_indexes_not_unique() {
    let f = mysql(
        "CREATE TABLE t (
            a INT, b INT, c TEXT, d INT,
            KEY ix_a (a),
            FULLTEXT KEY ft_c (c),
            UNIQUE KEY uq_d (d)
        );",
    );
    assert_eq!(attr(&f, "sql:default.t#idx:ix_a", "unique"), false);
    assert_eq!(attr(&f, "sql:default.t#idx:ft_c", "unique"), false);
    assert_eq!(attr(&f, "sql:default.t#idx:uq_d", "unique"), true);
    assert_eq!(attr(&f, "sql:default.t.a", "unique"), false);
    assert_eq!(attr(&f, "sql:default.t.a", "indexed"), true);
    assert_eq!(attr(&f, "sql:default.t.c", "unique"), false);
    assert_eq!(attr(&f, "sql:default.t.d", "unique"), true);
}

#[test]
fn sqlite_strict_and_without_rowid_primary_keys_are_not_null() {
    let (f, _) = replay_with(
        SqlDialect::Sqlite,
        &[(
            "m.sql",
            "CREATE TABLE s (tenant_id TEXT PRIMARY KEY) STRICT;
             CREATE TABLE w (tenant_id TEXT, k TEXT, PRIMARY KEY (tenant_id, k)) WITHOUT ROWID;
             CREATE TABLE r (tenant_id TEXT PRIMARY KEY);",
        )],
    )
    .unwrap();
    assert_eq!(attr(&f, "sql:main.s.tenant_id", "nullable"), false);
    assert_eq!(attr(&f, "sql:main.w.tenant_id", "nullable"), false);
    assert_eq!(attr(&f, "sql:main.w.k", "nullable"), false);
    // An ordinary rowid table keeps the quirk.
    assert_eq!(attr(&f, "sql:main.r.tenant_id", "nullable"), true);
}

#[test]
fn dropping_a_referenced_key_needs_cascade_and_cascade_drops_the_foreign_keys() {
    let schema = "CREATE TABLE parent (id INT PRIMARY KEY);
         CREATE TABLE child (id INT PRIMARY KEY, parent_id INT REFERENCES parent (id));
         CREATE TABLE tree (id INT PRIMARY KEY, up INT REFERENCES tree (id));";
    let e = pg_err(&format!(
        "{schema} ALTER TABLE parent DROP CONSTRAINT parent_pkey;"
    ));
    assert!(e.message.contains("depends on it"), "{}", e.message);

    let f = pg(&format!(
        "{schema}
         ALTER TABLE parent DROP CONSTRAINT parent_pkey CASCADE;
         ALTER TABLE tree DROP CONSTRAINT tree_pkey CASCADE;
         DROP TABLE parent;"
    ));
    assert!(!has(&f, "sql:public.parent"));
    assert!(!has(&f, "sql:public.child#fk:child_parent_id_fkey"));
    assert!(!has(&f, "sql:public.tree#fk:tree_up_fkey"));
    assert!(rel(&f, "sql.Table.foreign_keys", "sql:public.child").is_empty());

    // Another unique key over the same columns keeps the foreign key valid.
    let f = pg(&format!(
        "{schema}
         ALTER TABLE parent ADD CONSTRAINT parent_id_key UNIQUE (id);
         ALTER TABLE parent DROP CONSTRAINT parent_pkey;"
    ));
    assert!(has(&f, "sql:public.child#fk:child_parent_id_fkey"));
}

#[test]
fn self_referencing_fk_drop_column_needs_cascade_and_never_panics() {
    let schema = "CREATE TABLE emp (
        id int PRIMARY KEY,
        mgr_id int REFERENCES emp (id)
    );";
    let e = pg_err(&format!("{schema} ALTER TABLE emp DROP COLUMN id;"));
    assert!(e.message.contains("depends on it"), "{}", e.message);
    assert!(e.message.contains("emp_mgr_id_fkey"), "{}", e.message);

    // CASCADE drops the self-referencing FK and the column cleanly (emit_schema must not panic).
    let f = pg(&format!("{schema} ALTER TABLE emp DROP COLUMN id CASCADE;"));
    assert!(!has(&f, "sql:public.emp.id"));
    assert!(has(&f, "sql:public.emp.mgr_id"));
    assert!(!has(&f, "sql:public.emp#fk:emp_mgr_id_fkey"));
    assert!(rel(&f, "sql.Table.foreign_keys", "sql:public.emp").is_empty());

    // Dropping the referencing column itself needs no CASCADE.
    let f = pg(&format!("{schema} ALTER TABLE emp DROP COLUMN mgr_id;"));
    assert!(has(&f, "sql:public.emp.id"));
    assert!(!has(&f, "sql:public.emp.mgr_id"));
    assert!(!has(&f, "sql:public.emp#fk:emp_mgr_id_fkey"));
}

#[test]
fn temp_tables_do_not_leak_across_migration_files() {
    let f = pg_files(&[
        ("001.sql", "CREATE TEMP TABLE items (tmp int);"),
        (
            "002.sql",
            "CREATE TABLE items (id int PRIMARY KEY);
             ALTER TABLE items ADD COLUMN name text;",
        ),
    ]);
    assert!(has(&f, "sql:public.items.id"));
    assert!(has(&f, "sql:public.items.name"));

    // DROP TABLE in a second file must drop the permanent table, not a leaked temp entry.
    let f = pg_files(&[
        ("001.sql", "CREATE TEMP TABLE items (tmp int);"),
        (
            "002.sql",
            "CREATE TABLE items (id int PRIMARY KEY);
             DROP TABLE items;",
        ),
    ]);
    assert!(!has(&f, "sql:public.items"));

    // And an ALTER TABLE without creating a permanent table in 002.sql must fail closed.
    let e = err_with(
        SqlDialect::Postgres,
        &[
            ("001.sql", "CREATE TEMP TABLE items (tmp int);"),
            ("002.sql", "ALTER TABLE items ADD COLUMN y int;"),
        ],
    );
    assert!(e.message.contains("does not exist"), "{}", e.message);
}

#[test]
fn execute_and_procedural_statements_fail_closed() {
    let e = pg_err("EXECUTE stmt;");
    assert!(e.message.contains("unsupported statement"), "{}", e.message);

    let e = err_with(
        SqlDialect::Generic,
        &[("m.sql", "IF TRUE THEN CREATE TABLE t (a int); END IF;")],
    );
    assert!(e.message.contains("unsupported statement"), "{}", e.message);

    let e = err_with(
        SqlDialect::Generic,
        &[("m.sql", "WHILE TRUE BEGIN CREATE TABLE t (a int); END;")],
    );
    assert!(e.message.contains("unsupported statement"), "{}", e.message);

    let e = err_with(
        SqlDialect::Generic,
        &[(
            "m.sql",
            "CASE WHEN TRUE THEN CREATE TABLE t (a int); END CASE;",
        )],
    );
    assert!(e.message.contains("unsupported statement"), "{}", e.message);
}

#[test]
fn drop_fk_and_rename_constraint_do_not_swallow_typos_with_unnamed_check() {
    // Table has an unnamed table-level CHECK constraint (`anonymous_constraints == 1`).
    let table = "CREATE TABLE t (
        a int,
        b int CONSTRAINT t_b_uq UNIQUE,
        CHECK (a > 0)
    );";
    let e = err_with(
        SqlDialect::MySql,
        &[(
            "m.sql",
            &format!("{table} ALTER TABLE t DROP FOREIGN KEY typo_fk;"),
        )],
    );
    assert!(
        e.message.contains("foreign key typo_fk does not exist"),
        "{}",
        e.message
    );

    // DROP FOREIGN KEY must not drop a UNIQUE constraint either.
    let e = err_with(
        SqlDialect::MySql,
        &[(
            "m.sql",
            &format!("{table} ALTER TABLE t DROP FOREIGN KEY t_b_uq;"),
        )],
    );
    assert!(
        e.message.contains("foreign key t_b_uq does not exist"),
        "{}",
        e.message
    );

    let e = pg_err(&format!(
        "{table} ALTER TABLE t RENAME CONSTRAINT typo_c TO new_c;"
    ));
    assert!(
        e.message.contains("constraint typo_c does not exist"),
        "{}",
        e.message
    );
}

#[test]
fn mysql_drop_primary_key_and_drop_index_enforce_constraints() {
    let schema = "CREATE TABLE parent (id INT PRIMARY KEY);
         CREATE TABLE child (id INT PRIMARY KEY, parent_id INT,
             CONSTRAINT child_parent_fk FOREIGN KEY (parent_id) REFERENCES parent (id));";
    let e = err_with(
        SqlDialect::MySql,
        &[(
            "m.sql",
            &format!("{schema} ALTER TABLE parent DROP PRIMARY KEY;"),
        )],
    );
    assert!(e.message.contains("depends on it"), "{}", e.message);

    let (f, _) = replay_with(
        SqlDialect::MySql,
        &[(
            "m.sql",
            &format!("{schema} ALTER TABLE parent DROP PRIMARY KEY CASCADE;"),
        )],
    )
    .unwrap();
    assert_eq!(attr(&f, "sql:default.parent", "has_primary_key"), false);
    assert!(!has(&f, "sql:default.child#fk:child_parent_fk"));

    // ALTER TABLE ... DROP INDEX must refuse to drop a constraint-backing index.
    let e = err_with(
        SqlDialect::MySql,
        &[(
            "m.sql",
            "CREATE TABLE t (a INT, UNIQUE KEY t_a_uq (a)); ALTER TABLE t DROP INDEX t_a_uq;",
        )],
    );
    assert!(
        e.message.contains("backs a unique constraint"),
        "{}",
        e.message
    );
}
