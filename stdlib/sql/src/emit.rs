//! Turns the replayed schema into Fact IR entities and relations.

use crate::model::{Elem, Loc, Schema, Table};
use crate::names::escape;
use serde_json::{Value, json};
use siv_extractor_sdk::{Emitter, ExtractionError};
use std::collections::BTreeMap;

pub fn table_id(t: &Table) -> String {
    format!("sql:{}.{}", escape(&t.schema.key), escape(&t.name.key))
}

fn column_id(t: &Table, col: u32) -> String {
    format!("{}.{}", table_id(t), escape(&t.col(col).name.key))
}

fn attrs<const N: usize>(pairs: [(&str, Value); N]) -> BTreeMap<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn csv(names: impl IntoIterator<Item = String>) -> String {
    names.into_iter().collect::<Vec<_>>().join(",")
}

pub fn emit_schema(schema: &Schema, out: &mut Emitter) -> Result<(), ExtractionError> {
    let entity = |out: &mut Emitter,
                  id: &str,
                  ty: &str,
                  a: BTreeMap<String, Value>,
                  loc: &Loc|
     -> Result<(), ExtractionError> { out.entity(id, ty, a, &loc.file, loc.line) };
    let relation = |out: &mut Emitter,
                    name: &str,
                    from: &str,
                    to: Vec<String>,
                    loc: &Loc|
     -> Result<(), ExtractionError> {
        if to.is_empty() {
            return Ok(());
        }
        out.relation(name, from, to, &loc.file, loc.line)
    };

    for t in schema.tables.values() {
        let tid = table_id(t);
        entity(
            out,
            &tid,
            "sql.Table",
            attrs([
                ("schema", json!(t.schema.text)),
                ("name", json!(t.name.text)),
                ("rls_enabled", json!(t.rls_enabled)),
                ("rls_forced", json!(t.rls_forced)),
                ("has_primary_key", json!(t.has_primary_key())),
            ]),
            &t.loc,
        )?;

        // `indexed`: the column leads a non-partial index (any PK/unique/exclude constraint
        // included). `unique`: a non-partial unique index on exactly this column.
        let leads = |c: u32| {
            t.indexes
                .iter()
                .any(|i| !i.partial && i.elems.first() == Some(&Elem::Col(c)))
        };
        let unique = |c: u32| {
            t.indexes
                .iter()
                .any(|i| i.unique && !i.partial && i.elems == [Elem::Col(c)])
        };
        let in_pk = |c: u32| {
            t.indexes.iter().any(|i| {
                i.origin == crate::model::Origin::PrimaryKey && i.elems.contains(&Elem::Col(c))
            })
        };
        for c in &t.columns {
            let cid = column_id(t, c.id);
            entity(
                out,
                &cid,
                "sql.Column",
                attrs([
                    ("name", json!(c.name.text)),
                    ("data_type", json!(c.data_type)),
                    ("nullable", json!(!c.not_null)),
                    ("has_default", json!(c.has_default)),
                    ("primary_key", json!(in_pk(c.id))),
                    ("unique", json!(unique(c.id))),
                    ("indexed", json!(leads(c.id))),
                ]),
                &c.loc,
            )?;
            relation(out, "sql.Table.columns", &tid, vec![cid], &c.loc)?;
        }

        for i in &t.indexes {
            let iid = format!("{tid}#idx:{}", escape(&i.name.key));
            let cols: Vec<String> = i.col_ids().iter().map(|c| column_id(t, *c)).collect();
            let names = i.elems.iter().filter_map(|e| match e {
                Elem::Col(c) => Some(t.col(*c).name.text.clone()),
                Elem::Expr(_) => None,
            });
            entity(
                out,
                &iid,
                "sql.Index",
                attrs([
                    ("name", json!(i.name.text)),
                    ("unique", json!(i.unique)),
                    ("origin", json!(i.origin.as_str())),
                    ("method", json!(i.method)),
                    ("partial", json!(i.partial)),
                    (
                        "has_expressions",
                        json!(i.elems.iter().any(|e| matches!(e, Elem::Expr(_)))),
                    ),
                    ("columns", json!(csv(names))),
                ]),
                &i.loc,
            )?;
            relation(out, "sql.Table.indexes", &tid, vec![iid.clone()], &i.loc)?;
            relation(out, "sql.Index.columns", &iid, cols, &i.loc)?;
        }

        for f in &t.fks {
            let fid = format!("{tid}#fk:{}", escape(&f.name.key));
            let rt = schema.table(f.ref_table);
            // `indexed`: some non-partial index of the table starts with exactly the columns of
            // the foreign key (in any order), so the referencing side of the key is searchable.
            let fk_indexed = t.indexes.iter().any(|i| {
                !i.partial
                    && i.elems.len() >= f.cols.len()
                    && i.elems[..f.cols.len()].iter().all(|e| match e {
                        Elem::Col(c) => f.cols.contains(c),
                        Elem::Expr(_) => false,
                    })
                    && f.cols
                        .iter()
                        .all(|c| i.elems[..f.cols.len()].contains(&Elem::Col(*c)))
            });
            entity(
                out,
                &fid,
                "sql.ForeignKey",
                attrs([
                    ("name", json!(f.name.text)),
                    (
                        "columns",
                        json!(csv(f.cols.iter().map(|c| t.col(*c).name.text.clone()))),
                    ),
                    ("ref_schema", json!(rt.schema.text)),
                    ("ref_table", json!(rt.name.text)),
                    (
                        "ref_columns",
                        json!(csv(f.ref_cols.iter().map(|c| rt.col(*c).name.text.clone()))),
                    ),
                    ("on_delete", json!(f.on_delete)),
                    ("on_update", json!(f.on_update)),
                    ("indexed", json!(fk_indexed)),
                ]),
                &f.loc,
            )?;
            relation(
                out,
                "sql.Table.foreign_keys",
                &tid,
                vec![fid.clone()],
                &f.loc,
            )?;
            relation(
                out,
                "sql.ForeignKey.columns",
                &fid,
                f.cols.iter().map(|c| column_id(t, *c)).collect(),
                &f.loc,
            )?;
            relation(
                out,
                "sql.ForeignKey.references",
                &fid,
                vec![table_id(rt)],
                &f.loc,
            )?;
            relation(
                out,
                "sql.ForeignKey.referenced_columns",
                &fid,
                f.ref_cols.iter().map(|c| column_id(rt, *c)).collect(),
                &f.loc,
            )?;
        }

        for p in &t.policies {
            let pid = format!("{tid}#policy:{}", escape(&p.name.key));
            let mut a = attrs([
                ("name", json!(p.name.text)),
                ("command", json!(p.command)),
                ("roles", json!(p.roles.join(","))),
                ("permissive", json!(p.permissive)),
            ]);
            if let Some(u) = &p.using {
                a.insert("using_expr".into(), json!(u));
            }
            if let Some(c) = &p.check {
                a.insert("check_expr".into(), json!(c));
            }
            entity(out, &pid, "sql.Policy", a, &p.loc)?;
            relation(out, "sql.Table.policies", &tid, vec![pid], &p.loc)?;
        }
    }
    Ok(())
}
