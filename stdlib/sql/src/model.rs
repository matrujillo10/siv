//! The replayed schema: tables, columns, indexes, foreign keys and policies, plus the
//! operations that keep it consistent (dependent indexes/FKs follow column renames and drops).
//! Operations return `Err(message)`; the replay adds the file and line.

use crate::names::{Kind, Name, SqlDialect};
use sqlparser::ast::{Ident, ObjectName};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

pub type Res<T> = Result<T, String>;

/// Where an entity was last defined: a project-relative file and a 1-based line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loc {
    pub file: Rc<str>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub id: u32,
    pub name: Name,
    pub data_type: String,
    pub not_null: bool,
    pub has_default: bool,
    pub loc: Loc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `CREATE INDEX` (or MySQL `KEY`/`INDEX`).
    Index,
    PrimaryKey,
    Unique,
    Exclude,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Index => "index",
            Origin::PrimaryKey => "primary_key",
            Origin::Unique => "unique",
            Origin::Exclude => "exclude",
        }
    }
    pub fn is_constraint(self) -> bool {
        self != Origin::Index
    }
}

/// One element of an index: a column of the table, or an expression (kept as SQL text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Elem {
    Col(u32),
    Expr(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub name: Name,
    pub origin: Origin,
    pub unique: bool,
    pub method: String,
    pub partial: bool,
    pub elems: Vec<Elem>,
    pub loc: Loc,
}

impl Index {
    pub fn col_ids(&self) -> Vec<u32> {
        let mut ids = Vec::new();
        for e in &self.elems {
            if let Elem::Col(c) = e
                && !ids.contains(c)
            {
                ids.push(*c);
            }
        }
        ids
    }
    fn uses(&self, col: u32) -> bool {
        self.elems.contains(&Elem::Col(col))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: Name,
    pub cols: Vec<u32>,
    pub ref_table: usize,
    pub ref_cols: Vec<u32>,
    pub on_delete: String,
    pub on_update: String,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub name: Name,
    pub command: String,
    pub roles: Vec<String>,
    pub permissive: bool,
    pub using: Option<String>,
    pub check: Option<String>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub schema: Name,
    pub name: Name,
    pub loc: Loc,
    pub rls_enabled: bool,
    pub rls_forced: bool,
    pub columns: Vec<Column>,
    pub next_col: u32,
    pub indexes: Vec<Index>,
    pub fks: Vec<ForeignKey>,
    pub policies: Vec<Policy>,
    /// Keys of constraints that produce no entity (CHECK) and so only need their name tracked.
    pub other_constraints: BTreeSet<String>,
    /// CHECK/other constraints created without a name we can reproduce. `DROP CONSTRAINT x` of
    /// an unknown `x` is accepted while this is non-zero (it cannot affect any emitted fact).
    pub anonymous_constraints: usize,
    /// SQLite `STRICT` or `WITHOUT ROWID` table: every PRIMARY KEY column is NOT NULL, not only
    /// an `INTEGER PRIMARY KEY` (ordinary rowid tables let other key columns hold NULL).
    pub sqlite_pk_not_null: bool,
}

impl Table {
    pub fn qualified(&self) -> String {
        format!("{}.{}", self.schema.text, self.name.text)
    }
    pub fn col(&self, id: u32) -> &Column {
        self.columns
            .iter()
            .find(|c| c.id == id)
            .expect("column ids held by indexes and foreign keys always exist")
    }
    pub fn col_mut(&mut self, id: u32) -> &mut Column {
        self.columns
            .iter_mut()
            .find(|c| c.id == id)
            .expect("column ids held by indexes and foreign keys always exist")
    }
    pub fn col_by_key(&self, key: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name.key == key)
    }
    pub fn has_primary_key(&self) -> bool {
        self.indexes.iter().any(|i| i.origin == Origin::PrimaryKey)
    }
    /// A constraint or table-level name is already taken inside this table.
    pub fn constraint_taken(&self, key: &str) -> bool {
        self.indexes
            .iter()
            .any(|i| i.origin.is_constraint() && i.name.key == key)
            || self.fks.iter().any(|f| f.name.key == key)
            || self.other_constraints.contains(key)
    }
    pub fn columns_text(&self, ids: &[u32]) -> String {
        ids.iter()
            .map(|c| self.col(*c).name.text.clone())
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn pk_cols(&self) -> Option<Vec<u32>> {
        self.indexes
            .iter()
            .find(|i| i.origin == Origin::PrimaryKey)
            .map(Index::col_ids)
    }
}

/// The replay state: every table of the target as it stands after the statements so far.
pub struct Schema {
    pub dialect: SqlDialect,
    default_schema: Name,
    search_path: Vec<Name>,
    /// Search path to restore at COMMIT after `SET LOCAL search_path`.
    local_restore: Option<Vec<Name>>,
    pub tables: BTreeMap<usize, Table>,
    by_name: BTreeMap<(String, String), usize>,
    /// Keys of live temporary tables (created and dropped in the replay, never emitted).
    temp: BTreeSet<(String, String)>,
    next_table: usize,
}

impl Schema {
    pub fn new(dialect: SqlDialect, default_schema: &str) -> Self {
        let default_schema = Name::exact(default_schema);
        Schema {
            dialect,
            search_path: vec![default_schema.clone()],
            default_schema,
            local_restore: None,
            tables: BTreeMap::new(),
            by_name: BTreeMap::new(),
            temp: BTreeSet::new(),
            next_table: 0,
        }
    }

    // ---- search path ----

    pub fn reset_search_path(&mut self) {
        self.search_path = vec![self.default_schema.clone()];
        self.local_restore = None;
    }

    pub fn set_search_path(&mut self, path: Vec<Name>, local: bool) {
        if local {
            self.local_restore
                .get_or_insert_with(|| self.search_path.clone());
        }
        self.search_path = path;
    }

    /// COMMIT: a `SET LOCAL search_path` ends with the transaction.
    pub fn end_transaction(&mut self) {
        if let Some(p) = self.local_restore.take() {
            self.search_path = p;
        }
    }

    pub fn search_path_text(&self) -> String {
        let v: Vec<&str> = self.search_path.iter().map(|n| n.text.as_str()).collect();
        if v.is_empty() {
            "<empty>".to_string()
        } else {
            v.join(", ")
        }
    }

    // ---- names ----

    fn creation_schema(&self, explicit: Option<Name>) -> Res<Name> {
        match explicit {
            Some(s) => Ok(s),
            None => self.search_path.first().cloned().ok_or_else(|| {
                "no schema selected to create in: the search_path is empty and the name is not \
                 schema-qualified"
                    .to_string()
            }),
        }
    }

    /// Resolves the name of a table to be created.
    pub fn creation_name(&self, name: &ObjectName) -> Res<(Name, Name)> {
        let (s, t) = self.dialect.split_object(name, Kind::Table)?;
        Ok((self.creation_schema(s)?, t))
    }

    pub fn exact_table(&self, schema: &Name, name: &Name) -> Option<usize> {
        self.by_name
            .get(&(schema.key.clone(), name.key.clone()))
            .copied()
    }

    fn lookup_pair(&self, s: Option<Name>, t: &Name) -> Option<usize> {
        match s {
            Some(s) => self.by_name.get(&(s.key, t.key.clone())).copied(),
            None => self
                .search_path
                .iter()
                .find_map(|s| self.by_name.get(&(s.key.clone(), t.key.clone())).copied()),
        }
    }

    /// Finds an existing table; `Ok(None)` when it does not exist.
    pub fn find_table(&self, name: &ObjectName) -> Res<Option<usize>> {
        let (s, t) = self.dialect.split_object(name, Kind::Table)?;
        Ok(self.lookup_pair(s, &t))
    }

    pub fn require_table(&self, name: &ObjectName) -> Res<usize> {
        let (s, t) = self.dialect.split_object(name, Kind::Table)?;
        match self.lookup_pair(s.clone(), &t) {
            Some(id) => Ok(id),
            None => Err(match s {
                Some(s) => format!("table {}.{} does not exist", s.text, t.text),
                None => format!(
                    "table {} does not exist (search_path: {})",
                    t.text,
                    self.search_path_text()
                ),
            }),
        }
    }

    pub fn table(&self, id: usize) -> &Table {
        &self.tables[&id]
    }
    pub fn table_mut(&mut self, id: usize) -> &mut Table {
        self.tables.get_mut(&id).expect("live table id")
    }

    // ---- temporary tables ----

    pub fn is_temp(&self, name: &ObjectName) -> Res<bool> {
        let (s, t) = self.dialect.split_object(name, Kind::Table)?;
        // A temporary table shadows permanent ones when unqualified.
        Ok(match s {
            Some(s) => self.temp.contains(&(s.key, t.key)),
            None => self.temp.iter().any(|(_, k)| *k == t.key),
        })
    }
    pub fn add_temp(&mut self, name: &ObjectName) -> Res<()> {
        let (s, t) = self.dialect.split_object(name, Kind::Table)?;
        self.temp
            .insert((s.map(|n| n.key).unwrap_or_default(), t.key));
        Ok(())
    }
    pub fn clear_temp(&mut self) {
        self.temp.clear();
    }
    pub fn drop_temp(&mut self, name: &ObjectName) -> Res<()> {
        let (s, t) = self.dialect.split_object(name, Kind::Table)?;
        match s {
            Some(s) => {
                self.temp.remove(&(s.key, t.key));
            }
            None => self.temp.retain(|(_, k)| *k != t.key),
        }
        Ok(())
    }

    // ---- tables ----

    pub fn insert_table(&mut self, schema: Name, name: Name, loc: Loc) -> usize {
        let id = self.next_table;
        self.next_table += 1;
        self.by_name
            .insert((schema.key.clone(), name.key.clone()), id);
        self.tables.insert(
            id,
            Table {
                schema,
                name,
                loc,
                rls_enabled: false,
                rls_forced: false,
                columns: Vec::new(),
                next_col: 0,
                indexes: Vec::new(),
                fks: Vec::new(),
                policies: Vec::new(),
                other_constraints: BTreeSet::new(),
                anonymous_constraints: 0,
                sqlite_pk_not_null: false,
            },
        );
        id
    }

    pub fn rename_table(&mut self, id: usize, new_schema: Name, new_name: Name) -> Res<()> {
        let key = (new_schema.key.clone(), new_name.key.clone());
        if let Some(other) = self.by_name.get(&key)
            && *other != id
        {
            return Err(format!(
                "cannot rename to {}.{}: a table with that name already exists",
                new_schema.text, new_name.text
            ));
        }
        let t = self.table_mut(id);
        let old = (t.schema.key.clone(), t.name.key.clone());
        t.schema = new_schema;
        t.name = new_name;
        self.by_name.remove(&old);
        self.by_name.insert(key, id);
        Ok(())
    }

    /// Foreign keys that reference `table` (and, if given, `col`): `(table, fk name)`.
    /// `include_self` controls whether foreign keys on `table` itself are included (`DROP TABLE`
    /// ignores self-references; `DROP COLUMN` must check them).
    fn referencing(
        &self,
        table: usize,
        col: Option<u32>,
        include_self: bool,
    ) -> Vec<(usize, Name)> {
        let mut out = Vec::new();
        for (tid, t) in &self.tables {
            for fk in &t.fks {
                if fk.ref_table == table
                    && (include_self || *tid != table)
                    && col.is_none_or(|c| fk.ref_cols.contains(&c))
                {
                    out.push((*tid, fk.name.clone()));
                }
            }
        }
        out
    }

    /// Foreign keys (of any table, `table` itself included) whose referenced columns are exactly
    /// the set `cols` of `table`: the keys that depend on a unique constraint over `cols`.
    pub fn fks_referencing_key(&self, table: usize, cols: &[u32]) -> Vec<(usize, Name)> {
        let mut want = cols.to_vec();
        want.sort_unstable();
        want.dedup();
        let mut out = Vec::new();
        for (tid, t) in &self.tables {
            for fk in &t.fks {
                let mut got = fk.ref_cols.clone();
                got.sort_unstable();
                got.dedup();
                if fk.ref_table == table && got == want {
                    out.push((*tid, fk.name.clone()));
                }
            }
        }
        out
    }

    /// Drops a table; foreign keys of other tables that reference it make a plain drop an
    /// error (as in Postgres) and are removed with `cascade`.
    pub fn drop_table(&mut self, id: usize, cascade: bool) -> Res<()> {
        let deps = self.referencing(id, None, false);
        if !deps.is_empty() && !cascade {
            let (tid, fk) = &deps[0];
            return Err(format!(
                "cannot drop table {}: foreign key {} of table {} depends on it (use CASCADE)",
                self.table(id).qualified(),
                fk.text,
                self.table(*tid).qualified()
            ));
        }
        for (tid, fk) in deps {
            self.table_mut(tid).fks.retain(|f| f.name != fk);
        }
        let t = self.tables.remove(&id).expect("live table id");
        self.by_name.remove(&(t.schema.key, t.name.key));
        Ok(())
    }

    /// Tables of a schema, by id.
    pub fn tables_in_schema(&self, schema_key: &str) -> Vec<usize> {
        self.tables
            .iter()
            .filter(|(_, t)| t.schema.key == schema_key)
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn rename_schema(&mut self, old: &Name, new: Name) -> Res<()> {
        let ids = self.tables_in_schema(&old.key);
        for id in &ids {
            let t = self.table(*id);
            if self
                .by_name
                .contains_key(&(new.key.clone(), t.name.key.clone()))
            {
                return Err(format!(
                    "cannot rename schema {} to {}: table {} would collide",
                    old.text, new.text, t.name.text
                ));
            }
        }
        for id in ids {
            let t = self.table_mut(id);
            let name = t.name.clone();
            t.schema = new.clone();
            self.by_name.remove(&(old.key.clone(), name.key.clone()));
            self.by_name.insert((new.key.clone(), name.key), id);
        }
        for p in &mut self.search_path {
            if p.key == old.key {
                *p = new.clone();
            }
        }
        Ok(())
    }

    // ---- columns ----

    pub fn column_id(&self, tid: usize, ident: &Ident) -> Res<u32> {
        let t = self.table(tid);
        let n = self.dialect.fold(ident, Kind::Column);
        t.col_by_key(&n.key).map(|c| c.id).ok_or_else(|| {
            format!(
                "column {} does not exist in table {}",
                n.text,
                t.qualified()
            )
        })
    }

    pub fn column_ids(&self, tid: usize, idents: &[Ident]) -> Res<Vec<u32>> {
        idents.iter().map(|i| self.column_id(tid, i)).collect()
    }

    /// Adds a column; the caller has already checked it does not exist.
    pub fn push_column(&mut self, tid: usize, name: Name, data_type: String, loc: Loc) -> u32 {
        let t = self.table_mut(tid);
        let id = t.next_col;
        t.next_col += 1;
        t.columns.push(Column {
            id,
            name,
            data_type,
            not_null: false,
            has_default: false,
            loc,
        });
        id
    }

    /// Drops a column. Postgres semantics: indexes containing it go away with it, as do
    /// foreign keys it is part of; foreign keys that reference it (including self-referencing
    /// foreign keys on the same table) make a plain drop an error and are removed with `cascade`.
    pub fn drop_column(&mut self, tid: usize, col: u32, cascade: bool) -> Res<()> {
        let deps = self.referencing(tid, Some(col), true);
        if !deps.is_empty() && !cascade {
            let (other, fk) = &deps[0];
            return Err(format!(
                "cannot drop column {} of table {}: foreign key {} of table {} depends on it \
                 (use CASCADE)",
                self.table(tid).col(col).name.text,
                self.table(tid).qualified(),
                fk.text,
                self.table(*other).qualified()
            ));
        }
        for (other, fk) in deps {
            self.table_mut(other).fks.retain(|f| f.name != fk);
        }
        let t = self.table_mut(tid);
        t.indexes.retain(|i| !i.uses(col));
        t.fks.retain(|f| {
            !(f.cols.contains(&col) || f.ref_table == tid && f.ref_cols.contains(&col))
        });
        t.columns.retain(|c| c.id != col);
        Ok(())
    }

    // ---- indexes (schema-wide lookup) ----

    /// Does an index (or constraint index) with this name exist in the schema? Postgres and
    /// SQLite keep one namespace per schema; MySQL one per table (checked by the caller).
    pub fn index_name_taken(&self, schema_key: &str, key: &str) -> bool {
        self.tables
            .values()
            .filter(|t| t.schema.key == schema_key)
            .any(|t| t.indexes.iter().any(|i| i.name.key == key))
    }

    /// Finds an index by name: in `schema` when qualified, else in the first search-path schema
    /// that has one. Returns `(table id, position in the table's indexes)`.
    pub fn find_index(&self, schema: Option<&Name>, key: &str) -> Option<(usize, usize)> {
        let order: Vec<&Name> = match schema {
            Some(s) => vec![s],
            None => self.search_path.iter().collect(),
        };
        for s in order {
            for (tid, t) in &self.tables {
                if t.schema.key == s.key
                    && let Some(pos) = t.indexes.iter().position(|i| i.name.key == key)
                {
                    return Some((*tid, pos));
                }
            }
        }
        None
    }
}

/// `table_col1_col2_suffix`, Postgres' default naming (without its 63-byte truncation and
/// collision numbering, which the replay adds only for collisions).
pub fn synth_name(table: &str, cols: &[String], suffix: &str) -> String {
    if cols.is_empty() {
        format!("{table}_{suffix}")
    } else {
        format!("{table}_{}_{suffix}", cols.join("_"))
    }
}
