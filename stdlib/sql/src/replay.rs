//! Replays parsed statements into a [`Schema`].
//!
//! Every statement is either modelled, known to leave tables, columns, indexes, foreign keys
//! and policies unchanged (skipped), or an error: a statement kind this module has not
//! classified is never silently ignored.

use crate::model::{Elem, ForeignKey, Index, Loc, Origin, Policy, Res, Schema, synth_name};
use crate::names::{Kind, Name, SqlDialect};
use siv_extractor_sdk::ExtractionError;
use sqlparser::ast::{
    AlterColumnOperation, AlterIndexOperation, AlterPolicyOperation, AlterSchemaOperation,
    AlterTable, AlterTableOperation, ColumnDef, ColumnOption, ContextModifier, CreateIndex,
    CreatePolicy, CreateTable, Expr, ForeignKeyConstraint, FunctionArg, FunctionArgExpr,
    FunctionArguments, Ident, IndexColumn, ObjectName, ObjectType, Owner, Reset, SelectItem, Set,
    SetExpr, Spanned, Statement, TableConstraint, Use, Value,
};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Span, Token};
use std::rc::Rc;

/// Replays migration files, in the order given, into one schema.
pub struct Replayer {
    pub schema: Schema,
    /// Foreign keys of the statement being applied. They are resolved after the statement's
    /// columns and key constraints exist, so declaration order inside `CREATE TABLE` does not
    /// matter (Postgres adds them last as well).
    pending_fks: Vec<PendingFk>,
}

struct PendingFk {
    tid: usize,
    name: Option<Ident>,
    cols: Vec<u32>,
    fk: ForeignKeyConstraint,
    loc: Loc,
}

/// The 1-based line a parse error message mentions (`... at Line: 3, Column: 5`).
fn error_line(msg: &str) -> Option<usize> {
    let rest = &msg[msg.rfind("Line: ")? + "Line: ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn span_line(span: Span, fallback: usize) -> usize {
    if span.start.line > 0 {
        span.start.line as usize
    } else {
        fallback
    }
}

fn short(stmt: &Statement) -> String {
    let s = stmt.to_string();
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 80 {
        format!("{}...", one.chars().take(80).collect::<String>())
    } else {
        one
    }
}

impl Replayer {
    pub fn new(dialect: SqlDialect, default_schema: &str) -> Self {
        Replayer {
            schema: Schema::new(dialect, default_schema),
            pending_fks: Vec::new(),
        }
    }

    /// Parses `text` (the content of the project-relative `file`) and replays its statements.
    /// Session state (`search_path` and temporary tables) lasts to the end of the file.
    pub fn replay_file(&mut self, file: &str, text: &str) -> Result<(), ExtractionError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let rel: Rc<str> = Rc::from(file);
        self.schema.reset_search_path();
        self.schema.clear_temp();
        let dialect = self.schema.dialect.parser_dialect();
        let parse_err = |e: ParserError, fallback: usize| {
            ExtractionError::at(
                file,
                Some(error_line(&e.to_string()).unwrap_or(fallback)),
                format!("cannot parse SQL: {e}"),
            )
        };
        let mut parser = Parser::new(dialect.as_ref())
            .try_with_sql(text)
            .map_err(|e| parse_err(e, 1))?;
        let mut expecting_delimiter = false;
        loop {
            while parser.consume_token(&Token::SemiColon) {
                expecting_delimiter = false;
            }
            let next = parser.peek_token_ref();
            let line = (next.span.start.line as usize).max(1);
            if matches!(next.token, Token::EOF) {
                break;
            }
            if expecting_delimiter {
                return Err(ExtractionError::at(
                    file,
                    Some(line),
                    format!(
                        "cannot parse SQL: expected end of statement, found `{}`",
                        next.token
                    ),
                ));
            }
            if self.schema.dialect == SqlDialect::Postgres
                && matches!(&next.token, Token::Word(w) if w.keyword == Keyword::DO)
            {
                // `DO $$ ... $$`: sqlparser has no `DO` statement. Its body is opaque (a declared
                // blind spot); the tokenizer keeps a dollar-quoted body in one token, so the
                // statement ends at the next `;` token.
                loop {
                    match parser.next_token().token {
                        Token::SemiColon | Token::EOF => break,
                        _ => {}
                    }
                }
                continue;
            }
            let stmt = parser.parse_statement().map_err(|e| parse_err(e, line))?;
            expecting_delimiter = true;
            let loc = Loc {
                file: rel.clone(),
                line,
            };
            self.apply(&stmt, &loc)
                .map_err(|m| ExtractionError::at(file, Some(line), m))?;
        }
        Ok(())
    }

    fn apply(&mut self, stmt: &Statement, loc: &Loc) -> Res<()> {
        match stmt {
            Statement::CreateTable(ct) => self.create_table(ct, loc),
            Statement::AlterTable(at) => self.alter_table(at, loc),
            Statement::CreateIndex(ci) => self.create_index(ci, loc),
            Statement::Drop {
                object_type,
                if_exists,
                names,
                cascade,
                table,
                temporary,
                ..
            } => self.drop(
                stmt,
                *object_type,
                *if_exists,
                names,
                *cascade,
                table.as_ref(),
                *temporary,
            ),
            Statement::CreatePolicy(p) => self.create_policy(p, loc),
            Statement::AlterPolicy(p) => self.alter_policy(p, loc),
            Statement::DropPolicy(p) => self.drop_policy(p),
            Statement::AlterSchema(a) => {
                let (_, schema) = self.schema.dialect.split_object(&a.name, Kind::Schema)?;
                for op in &a.operations {
                    match op {
                        AlterSchemaOperation::Rename { name: new } => {
                            let (_, new) = self.schema.dialect.split_object(new, Kind::Schema)?;
                            self.schema.rename_schema(&schema, new)?;
                        }
                        AlterSchemaOperation::OwnerTo { .. } => {}
                        other => {
                            return Err(format!(
                                "unsupported ALTER SCHEMA operation `{other}` (only RENAME TO \
                                 and OWNER TO are modelled)"
                            ));
                        }
                    }
                }
                Ok(())
            }
            Statement::AlterIndex { name, operation } => {
                let AlterIndexOperation::RenameIndex { index_name } = operation;
                self.rename_index(name, index_name, loc)
            }
            Statement::RenameTable(pairs) => {
                for p in pairs {
                    let id = self.schema.require_table(&p.old_name)?;
                    let (s, n) = self.schema.creation_name(&p.new_name)?;
                    self.schema.rename_table(id, s, n)?;
                    self.schema.table_mut(id).loc = loc.clone();
                }
                Ok(())
            }
            Statement::Set(set) => self.set(stmt, set),
            Statement::Reset(r) => {
                match &r.reset {
                    Reset::ALL => self.schema.reset_search_path(),
                    Reset::ConfigurationParameter(p) if is_search_path(p) => {
                        self.schema.reset_search_path()
                    }
                    _ => {}
                }
                Ok(())
            }
            Statement::Use(u) => {
                // MySQL: `USE db` selects the schema unqualified names live in.
                if matches!(self.schema.dialect, SqlDialect::MySql | SqlDialect::Generic) {
                    match u {
                        Use::Object(n) | Use::Database(n) | Use::Schema(n) => {
                            let (_, n) = self.schema.dialect.split_object(n, Kind::Schema)?;
                            self.schema.set_search_path(vec![n], false);
                        }
                        other => {
                            return Err(format!("unsupported statement `{other}`"));
                        }
                    }
                }
                Ok(())
            }
            Statement::Query(q) => self.query(q),
            Statement::Commit { .. } => {
                self.schema.end_transaction();
                Ok(())
            }
            Statement::Rollback { .. } => Err(
                "ROLLBACK discards the schema changes made since BEGIN, which this extractor \
                 does not model"
                    .to_string(),
            ),
            s if is_schema_neutral(s) => Ok(()),
            other => Err(format!(
                "unsupported statement `{}`: it may change the schema and is not modelled",
                short(other)
            )),
        }
    }

    // ---- SET / queries ----

    fn set(&mut self, stmt: &Statement, set: &Set) -> Res<()> {
        let Set::SingleAssignment {
            scope,
            variable,
            values,
            ..
        } = set
        else {
            return Ok(());
        };
        if !is_search_path(variable) {
            return Ok(());
        }
        if self.schema.dialect != SqlDialect::Postgres {
            return Ok(());
        }
        let local = matches!(scope, Some(ContextModifier::Local));
        let mut raw: Vec<String> = Vec::new();
        let mut quoted: Vec<bool> = Vec::new();
        for v in values {
            match v {
                Expr::Identifier(i) => {
                    if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("default") {
                        self.schema.reset_search_path();
                        return Ok(());
                    }
                    raw.push(i.value.clone());
                    quoted.push(i.quote_style.is_some());
                }
                Expr::Value(v) => match &v.value {
                    Value::SingleQuotedString(s) => {
                        for part in s.split(',') {
                            let p = part.trim();
                            if let Some(inner) =
                                p.strip_prefix('"').and_then(|x| x.strip_suffix('"'))
                            {
                                raw.push(inner.to_string());
                                quoted.push(true);
                            } else if !p.is_empty() {
                                raw.push(p.to_string());
                                quoted.push(false);
                            }
                        }
                    }
                    other => {
                        return Err(format!(
                            "unsupported search_path value `{other}` in `{}`",
                            short(stmt)
                        ));
                    }
                },
                other => {
                    return Err(format!(
                        "unsupported search_path value `{other}` in `{}`",
                        short(stmt)
                    ));
                }
            }
        }
        self.set_path(raw, quoted, local);
        Ok(())
    }

    fn set_path(&mut self, raw: Vec<String>, quoted: Vec<bool>, local: bool) {
        let path: Vec<Name> = raw
            .into_iter()
            .zip(quoted)
            .filter(|(s, _)| s != "$user")
            .map(|(s, q)| Name::exact(if q { s } else { s.to_ascii_lowercase() }))
            .collect();
        self.schema.set_search_path(path, local);
    }

    /// `SELECT ... INTO <table>` creates a table of unknown columns; `SELECT set_config(
    /// 'search_path', '<path>', ...)` (as `pg_dump` writes it) sets the search path. Other
    /// queries do not change the schema.
    fn query(&mut self, q: &sqlparser::ast::Query) -> Res<()> {
        let SetExpr::Select(select) = q.body.as_ref() else {
            return Ok(());
        };
        if let Some(into) = &select.into {
            let target = into
                .targets
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            if !into.temporary {
                return Err(format!(
                    "SELECT ... INTO {target} creates a table whose columns are not modelled"
                ));
            }
            for t in &into.targets {
                let idents = match t {
                    Expr::Identifier(i) => vec![i.clone()],
                    Expr::CompoundIdentifier(v) => v.clone(),
                    other => {
                        return Err(format!("unsupported SELECT INTO target `{other}`"));
                    }
                };
                self.schema.add_temp(&ObjectName::from(idents))?;
            }
            return Ok(());
        }
        if self.schema.dialect != SqlDialect::Postgres {
            return Ok(());
        }
        for item in &select.projection {
            let (SelectItem::UnnamedExpr(Expr::Function(f))
            | SelectItem::ExprWithAlias {
                expr: Expr::Function(f),
                ..
            }) = item
            else {
                continue;
            };
            let name = f.name.to_string().to_ascii_lowercase();
            if name != "set_config" && name != "pg_catalog.set_config" {
                continue;
            }
            let FunctionArguments::List(list) = &f.args else {
                continue;
            };
            let lit = |i: usize| match list.args.get(i) {
                Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(v)))) => {
                    match &v.value {
                        Value::SingleQuotedString(s) => Some(s.clone()),
                        _ => None,
                    }
                }
                _ => None,
            };
            if lit(0).is_some_and(|s| s.eq_ignore_ascii_case("search_path")) {
                let Some(value) = lit(1) else {
                    return Err("set_config('search_path', ...) with a non-literal value".into());
                };
                let (mut raw, mut quoted) = (Vec::new(), Vec::new());
                for part in value.split(',') {
                    let p = part.trim();
                    if let Some(inner) = p.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
                        raw.push(inner.to_string());
                        quoted.push(true);
                    } else if !p.is_empty() {
                        raw.push(p.to_string());
                        quoted.push(false);
                    }
                }
                self.set_path(raw, quoted, false);
            }
        }
        Ok(())
    }

    // ---- DROP ----

    #[allow(clippy::too_many_arguments)]
    fn drop(
        &mut self,
        stmt: &Statement,
        object_type: ObjectType,
        if_exists: bool,
        names: &[ObjectName],
        cascade: bool,
        on_table: Option<&ObjectName>,
        temporary: bool,
    ) -> Res<()> {
        match object_type {
            ObjectType::Table => {
                for name in names {
                    if temporary || self.schema.is_temp(name)? {
                        self.schema.drop_temp(name)?;
                        continue;
                    }
                    match self.schema.find_table(name)? {
                        Some(id) => self.schema.drop_table(id, cascade)?,
                        None if if_exists => {}
                        None => {
                            self.schema.require_table(name)?;
                        }
                    }
                }
                Ok(())
            }
            ObjectType::Index => {
                for name in names {
                    self.drop_index(name, on_table, if_exists)?;
                }
                Ok(())
            }
            ObjectType::Schema => {
                for name in names {
                    let (_, s) = self.schema.dialect.split_object(name, Kind::Schema)?;
                    let ids = self.schema.tables_in_schema(&s.key);
                    if !ids.is_empty() && !cascade {
                        return Err(format!(
                            "cannot drop schema {}: it still contains table {} (use CASCADE)",
                            s.text,
                            self.schema.table(ids[0]).name.text
                        ));
                    }
                    // Foreign keys between tables of the dropped schema vanish with them.
                    for id in &ids {
                        self.schema.table_mut(*id).fks.clear();
                    }
                    for id in ids {
                        self.schema.drop_table(id, true)?;
                    }
                }
                Ok(())
            }
            ObjectType::View
            | ObjectType::MaterializedView
            | ObjectType::Sequence
            | ObjectType::Type
            | ObjectType::Collation
            | ObjectType::Database
            | ObjectType::Role
            | ObjectType::User
            | ObjectType::Group => Ok(()),
            _ => Err(format!(
                "unsupported statement `{}`: dropping this object kind is not modelled",
                short(stmt)
            )),
        }
    }

    fn drop_index(
        &mut self,
        name: &ObjectName,
        on_table: Option<&ObjectName>,
        if_exists: bool,
    ) -> Res<()> {
        let (s, n) = self.schema.dialect.split_object(name, Kind::Index)?;
        let found = if let Some(t) = on_table {
            // MySQL `DROP INDEX name ON table`
            let Some(tid) = self.schema.find_table(t)? else {
                return if if_exists {
                    Ok(())
                } else {
                    self.schema.require_table(t).map(|_| ())
                };
            };
            self.schema
                .table(tid)
                .indexes
                .iter()
                .position(|i| i.name.key == n.key)
                .map(|p| (tid, p))
        } else {
            self.schema.find_index(s.as_ref(), &n.key)
        };
        match found {
            Some((tid, pos)) => {
                let t = self.schema.table_mut(tid);
                if t.indexes[pos].origin.is_constraint() {
                    return Err(format!(
                        "cannot drop index {}: it backs a {} constraint (use ALTER TABLE ... \
                         DROP CONSTRAINT)",
                        n.text,
                        t.indexes[pos].origin.as_str()
                    ));
                }
                t.indexes.remove(pos);
                Ok(())
            }
            None if if_exists => Ok(()),
            None => Err(format!("index {} does not exist", name)),
        }
    }

    fn rename_index(&mut self, name: &ObjectName, new: &ObjectName, loc: &Loc) -> Res<()> {
        let (s, n) = self.schema.dialect.split_object(name, Kind::Index)?;
        let (_, new_n) = self.schema.dialect.split_object(new, Kind::Index)?;
        let (tid, pos) = self
            .schema
            .find_index(s.as_ref(), &n.key)
            .ok_or_else(|| format!("index {name} does not exist"))?;
        let schema_key = self.schema.table(tid).schema.key.clone();
        if self.schema.index_name_taken(&schema_key, &new_n.key) {
            return Err(format!("index {} already exists", new_n.text));
        }
        let ix = &mut self.schema.table_mut(tid).indexes[pos];
        ix.name = new_n;
        ix.loc = loc.clone();
        Ok(())
    }

    // ---- CREATE TABLE ----

    fn create_table(&mut self, ct: &CreateTable, loc: &Loc) -> Res<()> {
        if ct.temporary {
            return self.schema.add_temp(&ct.name);
        }
        let unsupported = |what: &str| {
            Err(format!(
                "CREATE TABLE {} ... {what} is not modelled (its column set cannot be derived)",
                ct.name
            ))
        };
        if ct.query.is_some() {
            return unsupported("AS SELECT");
        }
        if ct.like.is_some() {
            return unsupported("LIKE");
        }
        if ct.clone.is_some() {
            return unsupported("CLONE");
        }
        if ct.inherits.is_some() {
            return unsupported("INHERITS");
        }
        if ct.partition_of.is_some() {
            return unsupported("PARTITION OF");
        }
        if ct.external {
            return unsupported("EXTERNAL");
        }
        let (schema, name) = self.schema.creation_name(&ct.name)?;
        if let Some(existing) = self.schema.exact_table(&schema, &name) {
            if ct.if_not_exists {
                return Ok(());
            }
            if ct.or_replace {
                self.schema.drop_table(existing, false)?;
            } else {
                return Err(format!(
                    "table {}.{} already exists",
                    schema.text, name.text
                ));
            }
        }
        let tid = self.schema.insert_table(schema, name, loc.clone());
        if self.schema.dialect == SqlDialect::Sqlite {
            self.schema.table_mut(tid).sqlite_pk_not_null =
                ct.sqlite_table_options.options.iter().any(|o| {
                    matches!(
                        o,
                        sqlparser::ast::SqliteTableOption::Strict
                            | sqlparser::ast::SqliteTableOption::WithoutRowid
                    )
                });
        }
        for def in &ct.columns {
            self.add_column(tid, def, loc)?;
        }
        for c in &ct.constraints {
            self.add_table_constraint(tid, c, loc, true)?;
        }
        self.flush_fks()
    }

    fn add_column(&mut self, tid: usize, def: &ColumnDef, stmt_loc: &Loc) -> Res<u32> {
        let name = self.schema.dialect.fold(&def.name, Kind::Column);
        if self.schema.table(tid).col_by_key(&name.key).is_some() {
            return Err(format!(
                "column {} of table {} already exists",
                name.text,
                self.schema.table(tid).qualified()
            ));
        }
        let loc = Loc {
            file: stmt_loc.file.clone(),
            line: span_line(def.name.span, stmt_loc.line),
        };
        let data_type = type_text(&def.data_type);
        let col = self
            .schema
            .push_column(tid, name, data_type.clone(), loc.clone());
        let serial = matches!(
            data_type.to_ascii_lowercase().as_str(),
            "serial" | "bigserial" | "smallserial" | "serial2" | "serial4" | "serial8"
        );
        if serial && self.schema.dialect == SqlDialect::Postgres {
            let c = self.schema.table_mut(tid).col_mut(col);
            c.not_null = true;
            c.has_default = true;
        }
        let opts: Vec<(Option<&Ident>, &ColumnOption)> = def
            .options
            .iter()
            .map(|o| (o.name.as_ref(), &o.option))
            .collect();
        self.apply_column_options(tid, col, &opts, &loc)?;
        Ok(col)
    }

    fn apply_column_options(
        &mut self,
        tid: usize,
        col: u32,
        opts: &[(Option<&Ident>, &ColumnOption)],
        loc: &Loc,
    ) -> Res<()> {
        for (cname, opt) in opts {
            match opt {
                ColumnOption::Null => self.schema.table_mut(tid).col_mut(col).not_null = false,
                ColumnOption::NotNull => self.schema.table_mut(tid).col_mut(col).not_null = true,
                ColumnOption::Default(_) | ColumnOption::Identity(_) => {
                    self.schema.table_mut(tid).col_mut(col).has_default = true
                }
                ColumnOption::Generated { .. } => {
                    self.schema.table_mut(tid).col_mut(col).has_default = true
                }
                ColumnOption::DialectSpecific(tokens) => {
                    let auto = tokens.iter().any(|t| {
                        matches!(t, Token::Word(w) if {
                            let v = w.value.to_ascii_uppercase();
                            v == "AUTO_INCREMENT" || v == "AUTOINCREMENT"
                        })
                    });
                    if auto {
                        self.schema.table_mut(tid).col_mut(col).has_default = true;
                    }
                }
                ColumnOption::PrimaryKey(pk) => {
                    let n = (*cname).or(pk.name.as_ref());
                    self.add_key(tid, Origin::PrimaryKey, n, vec![Elem::Col(col)], None, loc)?;
                }
                ColumnOption::Unique(u) => {
                    let n = (*cname).or(u.name.as_ref());
                    self.add_key(tid, Origin::Unique, n, vec![Elem::Col(col)], None, loc)?;
                }
                ColumnOption::ForeignKey(fk) => {
                    self.pending_fks.push(PendingFk {
                        tid,
                        name: (*cname).or(fk.name.as_ref()).cloned(),
                        cols: vec![col],
                        fk: fk.clone(),
                        loc: loc.clone(),
                    });
                }
                ColumnOption::Check(c) => {
                    let n = (*cname).or(c.name.as_ref());
                    let table = self.schema.table(tid).name.text.clone();
                    let colname = self.schema.table(tid).col(col).name.text.clone();
                    let synth = format!("{table}_{colname}_check");
                    self.add_other_constraint(tid, n, Some(synth))?;
                }
                // Collation, comment, character set, ON UPDATE, MySQL INVISIBLE, SQLite
                // ON CONFLICT, ClickHouse and Snowflake options: none changes the modelled facts.
                _ => {}
            }
        }
        Ok(())
    }

    /// A constraint that yields no entity (CHECK): only its name matters, for DROP CONSTRAINT.
    fn add_other_constraint(
        &mut self,
        tid: usize,
        name: Option<&Ident>,
        synthesized: Option<String>,
    ) -> Res<()> {
        let dialect = self.schema.dialect;
        let key = match name {
            Some(n) => Some(dialect.fold(n, Kind::Constraint)),
            None => synthesized.map(Name::exact),
        };
        let t = self.schema.table_mut(tid);
        match key {
            Some(k) => {
                if t.constraint_taken(&k.key) {
                    if name.is_some() {
                        return Err(format!(
                            "constraint {} of table {} already exists",
                            k.text,
                            t.qualified()
                        ));
                    }
                    // Two unnamed checks on one column: the second keeps no name of its own.
                    t.anonymous_constraints += 1;
                } else {
                    t.other_constraints.insert(k.key);
                }
            }
            None => t.anonymous_constraints += 1,
        }
        Ok(())
    }

    // ---- constraints and indexes ----

    fn index_elems(&self, tid: usize, cols: &[IndexColumn], allow_expr: bool) -> Res<Vec<Elem>> {
        let mut out = Vec::new();
        for ic in cols {
            let mut e = &ic.column.expr;
            while let Expr::Nested(inner) = e {
                e = inner;
            }
            match e {
                Expr::Identifier(i) => out.push(Elem::Col(self.schema.column_id(tid, i)?)),
                // MySQL prefix length: `KEY (name(10))`
                Expr::Function(f)
                    if self.schema.dialect == SqlDialect::MySql
                        && f.name.0.len() == 1
                        && matches!(&f.args, FunctionArguments::List(l) if l.args.len() == 1) =>
                {
                    let id = f.name.0[0]
                        .as_ident()
                        .ok_or_else(|| format!("unsupported index element `{e}`"))?;
                    out.push(Elem::Col(self.schema.column_id(tid, id)?));
                }
                other if allow_expr => out.push(Elem::Expr(other.to_string())),
                other => {
                    return Err(format!(
                        "`{other}` is not a plain column (constraints cannot use expressions)"
                    ));
                }
            }
        }
        Ok(out)
    }

    fn elem_names(&self, tid: usize, elems: &[Elem]) -> Vec<String> {
        let t = self.schema.table(tid);
        elems
            .iter()
            .map(|e| match e {
                Elem::Col(c) => t.col(*c).name.text.clone(),
                Elem::Expr(_) => "expr".to_string(),
            })
            .collect()
    }

    /// Picks a free name for an index or key: `given`, else the synthesized one (numbered on
    /// collision, as Postgres does).
    fn index_name(
        &self,
        tid: usize,
        origin: Origin,
        given: Option<&Ident>,
        elems: &[Elem],
    ) -> Res<Name> {
        let t = self.schema.table(tid);
        let taken = |key: &str| {
            t.constraint_taken(key)
                || match self.schema.dialect {
                    SqlDialect::Postgres | SqlDialect::Sqlite => {
                        self.schema.index_name_taken(&t.schema.key, key)
                    }
                    _ => t.indexes.iter().any(|i| i.name.key == key),
                }
        };
        let kind = if origin == Origin::Index {
            Kind::Index
        } else {
            Kind::Constraint
        };
        if let Some(g) = given {
            let n = self.schema.dialect.fold(g, kind);
            if taken(&n.key) {
                return Err(format!(
                    "{} {} already exists",
                    if origin == Origin::Index {
                        "index"
                    } else {
                        "constraint"
                    },
                    n.text
                ));
            }
            return Ok(n);
        }
        let cols = self.elem_names(tid, elems);
        let table = &t.name.text;
        let mut n = 0usize;
        loop {
            let base = match origin {
                Origin::PrimaryKey => {
                    if n == 0 {
                        format!("{table}_pkey")
                    } else {
                        format!("{table}_pkey{n}")
                    }
                }
                _ => {
                    let suffix = match origin {
                        Origin::Unique => "key",
                        Origin::Exclude => "excl",
                        _ => "idx",
                    };
                    let mut c = cols.clone();
                    if n > 0
                        && let Some(last) = c.last_mut()
                    {
                        last.push_str(&n.to_string());
                    }
                    synth_name(table, &c, suffix)
                }
            };
            let name = if t.name.text == t.name.key {
                Name::exact(base)
            } else {
                // Case-insensitive dialects: keep the spelling, compare lower-case.
                Name {
                    key: base.to_ascii_lowercase(),
                    text: base,
                }
            };
            if !taken(&name.key) {
                return Ok(name);
            }
            n += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_key(
        &mut self,
        tid: usize,
        origin: Origin,
        name: Option<&Ident>,
        elems: Vec<Elem>,
        method: Option<String>,
        loc: &Loc,
    ) -> Res<()> {
        if origin == Origin::PrimaryKey && self.schema.table(tid).has_primary_key() {
            return Err(format!(
                "multiple primary keys for table {} are not allowed",
                self.schema.table(tid).qualified()
            ));
        }
        let name = self.index_name(tid, origin, name, &elems)?;
        let dialect = self.schema.dialect;
        let t = self.schema.table_mut(tid);
        if origin == Origin::PrimaryKey {
            let single_int = elems.len() == 1
                && matches!(elems[0], Elem::Col(c)
                    if t.col(c).data_type.eq_ignore_ascii_case("integer"));
            // SQLite lets non-INTEGER primary-key columns of an ordinary rowid table hold NULL (a
            // long-standing quirk); STRICT and WITHOUT ROWID tables do not.
            if dialect != SqlDialect::Sqlite || single_int || t.sqlite_pk_not_null {
                for e in &elems {
                    if let Elem::Col(c) = e {
                        t.col_mut(*c).not_null = true;
                    }
                }
            }
        }
        t.indexes.push(Index {
            name,
            origin,
            // A table-level `KEY`/`INDEX`/`FULLTEXT`/`SPATIAL` is an ordinary index.
            unique: matches!(origin, Origin::PrimaryKey | Origin::Unique),
            method: method.unwrap_or_else(|| "btree".to_string()),
            partial: false,
            elems,
            loc: loc.clone(),
        });
        Ok(())
    }

    fn add_table_constraint(
        &mut self,
        tid: usize,
        c: &TableConstraint,
        stmt_loc: &Loc,
        defer_fk: bool,
    ) -> Res<()> {
        let loc = &Loc {
            file: stmt_loc.file.clone(),
            line: span_line(c.span(), stmt_loc.line),
        };
        match c {
            TableConstraint::PrimaryKey(pk) => {
                let elems = self.index_elems(tid, &pk.columns, false)?;
                let m = pk.index_type.as_ref().map(|m| m.to_string().to_lowercase());
                self.add_key(tid, Origin::PrimaryKey, pk.name.as_ref(), elems, m, loc)
            }
            TableConstraint::Unique(u) => {
                let elems = self.index_elems(tid, &u.columns, false)?;
                let m = u.index_type.as_ref().map(|m| m.to_string().to_lowercase());
                // MySQL `[CONSTRAINT c] UNIQUE KEY idx (...)` names the index `idx`, else `c`.
                let name = u.index_name.as_ref().or(u.name.as_ref());
                self.add_key(tid, Origin::Unique, name, elems, m, loc)
            }
            TableConstraint::ForeignKey(fk) => {
                let cols = self.schema.column_ids(tid, &fk.columns)?;
                self.pending_fks.push(PendingFk {
                    tid,
                    name: fk.name.clone(),
                    cols,
                    fk: fk.clone(),
                    loc: loc.clone(),
                });
                if !defer_fk {
                    self.flush_fks()?;
                }
                Ok(())
            }
            TableConstraint::Check(ch) => self.add_other_constraint(tid, ch.name.as_ref(), None),
            TableConstraint::Exclude(ex) => {
                let cols: Vec<IndexColumn> = ex.elements.iter().map(|e| e.column.clone()).collect();
                let elems = self.index_elems(tid, &cols, true)?;
                let m = ex.index_method.as_ref().map(|m| m.value.to_lowercase());
                self.add_key(tid, Origin::Exclude, ex.name.as_ref(), elems, m, loc)
            }
            TableConstraint::Index(ix) => {
                let elems = self.index_elems(tid, &ix.columns, true)?;
                let m = ix.index_type.as_ref().map(|m| m.to_string().to_lowercase());
                self.add_key(tid, Origin::Index, ix.name.as_ref(), elems, m, loc)
            }
            TableConstraint::FulltextOrSpatial(f) => {
                let elems = self.index_elems(tid, &f.columns, true)?;
                let m = if f.fulltext { "fulltext" } else { "spatial" };
                self.add_key(
                    tid,
                    Origin::Index,
                    f.opt_index_name.as_ref(),
                    elems,
                    Some(m.to_string()),
                    loc,
                )
            }
            TableConstraint::PrimaryKeyUsingIndex(u) | TableConstraint::UniqueUsingIndex(u) => {
                let origin = if matches!(c, TableConstraint::PrimaryKeyUsingIndex(_)) {
                    Origin::PrimaryKey
                } else {
                    Origin::Unique
                };
                self.promote_index(tid, origin, u.name.as_ref(), &u.index_name, loc)
            }
        }
    }

    /// `ADD PRIMARY KEY|UNIQUE USING INDEX idx`: an existing unique index becomes a constraint
    /// (Postgres renames the index to the constraint name when one is given).
    fn promote_index(
        &mut self,
        tid: usize,
        origin: Origin,
        constraint: Option<&Ident>,
        index: &Ident,
        loc: &Loc,
    ) -> Res<()> {
        let key = self.schema.dialect.fold(index, Kind::Index);
        let t = self.schema.table(tid);
        let Some(pos) = t.indexes.iter().position(|i| i.name.key == key.key) else {
            return Err(format!(
                "index {} does not exist on table {}",
                key.text,
                t.qualified()
            ));
        };
        let ix = &t.indexes[pos];
        if ix.origin != Origin::Index || !ix.unique || ix.partial {
            return Err(format!(
                "index {} cannot back a constraint (it must be a non-partial unique index)",
                key.text
            ));
        }
        if ix.elems.iter().any(|e| matches!(e, Elem::Expr(_))) {
            return Err(format!(
                "index {} has expression elements and cannot back a constraint",
                key.text
            ));
        }
        if origin == Origin::PrimaryKey && t.has_primary_key() {
            return Err(format!(
                "multiple primary keys for table {} are not allowed",
                t.qualified()
            ));
        }
        let new_name = match constraint {
            Some(c) => self.schema.dialect.fold(c, Kind::Constraint),
            None => ix.name.clone(),
        };
        if new_name.key != key.key && t.constraint_taken(&new_name.key) {
            return Err(format!("constraint {} already exists", new_name.text));
        }
        let t = self.schema.table_mut(tid);
        let cols = t.indexes[pos].col_ids();
        t.indexes[pos].origin = origin;
        t.indexes[pos].name = new_name;
        t.indexes[pos].loc = loc.clone();
        if origin == Origin::PrimaryKey {
            for c in cols {
                t.col_mut(c).not_null = true;
            }
        }
        Ok(())
    }

    fn flush_fks(&mut self) -> Res<()> {
        for p in std::mem::take(&mut self.pending_fks) {
            self.add_fk(
                p.tid,
                p.name.as_ref(),
                p.cols,
                &p.fk.foreign_table,
                &p.fk.referred_columns,
                p.fk.on_delete.as_ref(),
                p.fk.on_update.as_ref(),
                &p.loc,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_fk(
        &mut self,
        tid: usize,
        name: Option<&Ident>,
        cols: Vec<u32>,
        foreign_table: &ObjectName,
        referred: &[Ident],
        on_delete: Option<&sqlparser::ast::ReferentialAction>,
        on_update: Option<&sqlparser::ast::ReferentialAction>,
        loc: &Loc,
    ) -> Res<()> {
        let Some(ref_tid) = self.schema.find_table(foreign_table)? else {
            return Err(format!(
                "foreign key references table {foreign_table}, which does not exist"
            ));
        };
        let ref_cols = if referred.is_empty() {
            self.schema.table(ref_tid).pk_cols().ok_or_else(|| {
                format!(
                    "foreign key references table {} without column list, but it has no primary key",
                    self.schema.table(ref_tid).qualified()
                )
            })?
        } else {
            self.schema.column_ids(ref_tid, referred)?
        };
        if ref_cols.len() != cols.len() {
            return Err(format!(
                "foreign key has {} column(s) but references {} column(s) of {}",
                cols.len(),
                ref_cols.len(),
                self.schema.table(ref_tid).qualified()
            ));
        }
        if self.schema.dialect == SqlDialect::Postgres && !referred.is_empty() {
            let mut want = ref_cols.clone();
            want.sort_unstable();
            let ok = self.schema.table(ref_tid).indexes.iter().any(|i| {
                i.unique && !i.partial && {
                    let mut have = i.col_ids();
                    have.sort_unstable();
                    have == want && i.elems.len() == want.len()
                }
            });
            if !ok {
                return Err(format!(
                    "there is no unique constraint on ({}) of table {} matching the foreign key",
                    self.schema.table(ref_tid).columns_text(&ref_cols),
                    self.schema.table(ref_tid).qualified()
                ));
            }
        }
        let fk_name = match name {
            Some(n) => {
                let n = self.schema.dialect.fold(n, Kind::Constraint);
                if self.schema.table(tid).constraint_taken(&n.key) {
                    return Err(format!(
                        "constraint {} of table {} already exists",
                        n.text,
                        self.schema.table(tid).qualified()
                    ));
                }
                n
            }
            None => {
                let t = self.schema.table(tid);
                let names: Vec<String> = cols.iter().map(|c| t.col(*c).name.text.clone()).collect();
                let mut n = 0usize;
                loop {
                    let mut c = names.clone();
                    if n > 0
                        && let Some(l) = c.last_mut()
                    {
                        l.push_str(&n.to_string());
                    }
                    let text = synth_name(&t.name.text, &c, "fkey");
                    let key = if t.name.text == t.name.key {
                        text.clone()
                    } else {
                        text.to_ascii_lowercase()
                    };
                    if !t.constraint_taken(&key) {
                        break Name { text, key };
                    }
                    n += 1;
                }
            }
        };
        let action = |a: Option<&sqlparser::ast::ReferentialAction>| {
            a.map(|a| a.to_string())
                .unwrap_or_else(|| "NO ACTION".to_string())
        };
        self.schema.table_mut(tid).fks.push(ForeignKey {
            name: fk_name,
            cols,
            ref_table: ref_tid,
            ref_cols,
            on_delete: action(on_delete),
            on_update: action(on_update),
            loc: loc.clone(),
        });
        Ok(())
    }

    fn create_index(&mut self, ci: &CreateIndex, loc: &Loc) -> Res<()> {
        let Some(tid) = self.schema.find_table(&ci.table_name)? else {
            if self.schema.is_temp(&ci.table_name)? {
                return Ok(());
            }
            return self.schema.require_table(&ci.table_name).map(|_| ());
        };
        let elems = self.index_elems(tid, &ci.columns, true)?;
        let given = match &ci.name {
            Some(n) => {
                if n.0.len() > 1 {
                    // An index lives in its table's schema; a qualified name must agree.
                    let (s, _) = self.schema.dialect.split_object(n, Kind::Index)?;
                    if let Some(s) = s
                        && s.key != self.schema.table(tid).schema.key
                    {
                        return Err(format!(
                            "index {n} must be in the schema of table {}",
                            self.schema.table(tid).qualified()
                        ));
                    }
                }
                n.0.last().and_then(|p| p.as_ident())
            }
            None => None,
        };
        if let Some(g) = given {
            let key = self.schema.dialect.fold(g, Kind::Index);
            let exists = self
                .schema
                .table(tid)
                .indexes
                .iter()
                .any(|i| i.name.key == key.key)
                || (matches!(
                    self.schema.dialect,
                    SqlDialect::Postgres | SqlDialect::Sqlite
                ) && self
                    .schema
                    .index_name_taken(&self.schema.table(tid).schema.key, &key.key));
            if exists && ci.if_not_exists {
                return Ok(());
            }
        }
        let name = self.index_name(tid, Origin::Index, given, &elems)?;
        let method = ci.using.as_ref().map(|m| m.to_string().to_lowercase());
        self.schema.table_mut(tid).indexes.push(Index {
            name,
            origin: Origin::Index,
            unique: ci.unique,
            method: method.unwrap_or_else(|| "btree".to_string()),
            partial: ci.predicate.is_some(),
            elems,
            loc: loc.clone(),
        });
        Ok(())
    }

    // ---- policies ----

    fn create_policy(&mut self, p: &CreatePolicy, loc: &Loc) -> Res<()> {
        let tid = self.schema.require_table(&p.table_name)?;
        let name = self.schema.dialect.fold(&p.name, Kind::Policy);
        let t = self.schema.table(tid);
        if t.policies.iter().any(|x| x.name.key == name.key) {
            return Err(format!(
                "policy {} for table {} already exists",
                name.text,
                t.qualified()
            ));
        }
        let roles = self.roles(p.to.as_deref());
        let policy = Policy {
            name,
            command: p
                .command
                .map(|c| c.to_string())
                .unwrap_or_else(|| "ALL".to_string()),
            roles,
            permissive: !matches!(
                p.policy_type,
                Some(sqlparser::ast::CreatePolicyType::Restrictive)
            ),
            using: p.using.as_ref().map(ToString::to_string),
            check: p.with_check.as_ref().map(ToString::to_string),
            loc: loc.clone(),
        };
        self.schema.table_mut(tid).policies.push(policy);
        Ok(())
    }

    fn roles(&self, to: Option<&[Owner]>) -> Vec<String> {
        let Some(to) = to else {
            return vec!["public".to_string()];
        };
        let mut v: Vec<String> = to
            .iter()
            .map(|o| match o {
                Owner::Ident(i) => self.schema.dialect.fold(i, Kind::Policy).text,
                Owner::CurrentRole => "current_role".to_string(),
                Owner::CurrentUser => "current_user".to_string(),
                Owner::SessionUser => "session_user".to_string(),
            })
            .collect();
        v.sort();
        v.dedup();
        v
    }

    fn alter_policy(&mut self, p: &sqlparser::ast::AlterPolicy, loc: &Loc) -> Res<()> {
        let tid = self.schema.require_table(&p.table_name)?;
        let name = self.schema.dialect.fold(&p.name, Kind::Policy);
        let roles = match &p.operation {
            AlterPolicyOperation::Apply { to: Some(to), .. } => Some(self.roles(Some(to))),
            _ => None,
        };
        let t = self.schema.table(tid);
        let Some(pos) = t.policies.iter().position(|x| x.name.key == name.key) else {
            return Err(format!(
                "policy {} for table {} does not exist",
                name.text,
                t.qualified()
            ));
        };
        match &p.operation {
            AlterPolicyOperation::Rename { new_name } => {
                let new = self.schema.dialect.fold(new_name, Kind::Policy);
                if self
                    .schema
                    .table(tid)
                    .policies
                    .iter()
                    .any(|x| x.name.key == new.key)
                {
                    return Err(format!("policy {} already exists", new.text));
                }
                let pol = &mut self.schema.table_mut(tid).policies[pos];
                pol.name = new;
                pol.loc = loc.clone();
            }
            AlterPolicyOperation::Apply {
                using, with_check, ..
            } => {
                let pol = &mut self.schema.table_mut(tid).policies[pos];
                if let Some(r) = roles {
                    pol.roles = r;
                }
                if let Some(u) = using {
                    pol.using = Some(u.to_string());
                }
                if let Some(c) = with_check {
                    pol.check = Some(c.to_string());
                }
                pol.loc = loc.clone();
            }
        }
        Ok(())
    }

    fn drop_policy(&mut self, p: &sqlparser::ast::DropPolicy) -> Res<()> {
        let Some(tid) = self.schema.find_table(&p.table_name)? else {
            return if p.if_exists {
                Ok(())
            } else {
                self.schema.require_table(&p.table_name).map(|_| ())
            };
        };
        let name = self.schema.dialect.fold(&p.name, Kind::Policy);
        let t = self.schema.table_mut(tid);
        match t.policies.iter().position(|x| x.name.key == name.key) {
            Some(pos) => {
                t.policies.remove(pos);
                Ok(())
            }
            None if p.if_exists => Ok(()),
            None => Err(format!(
                "policy {} for table {} does not exist",
                name.text,
                t.qualified()
            )),
        }
    }

    // ---- ALTER TABLE ----

    fn alter_table(&mut self, at: &AlterTable, loc: &Loc) -> Res<()> {
        if self.schema.is_temp(&at.name)? {
            return Ok(());
        }
        let tid = match self.schema.find_table(&at.name)? {
            Some(t) => t,
            None if at.if_exists => return Ok(()),
            None => return self.schema.require_table(&at.name).map(|_| ()),
        };
        for op in &at.operations {
            self.alter_op(tid, op, loc)?;
        }
        Ok(())
    }

    fn alter_op(&mut self, tid: usize, op: &AlterTableOperation, loc: &Loc) -> Res<()> {
        use AlterTableOperation as Op;
        match op {
            Op::AddColumn {
                if_not_exists,
                column_def,
                ..
            } => {
                let n = self.schema.dialect.fold(&column_def.name, Kind::Column);
                if *if_not_exists && self.schema.table(tid).col_by_key(&n.key).is_some() {
                    return Ok(());
                }
                self.add_column(tid, column_def, loc)?;
                self.flush_fks()
            }
            Op::DropColumn {
                column_names,
                if_exists,
                drop_behavior,
                ..
            } => {
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
                for n in column_names {
                    let name = self.schema.dialect.fold(n, Kind::Column);
                    match self.schema.table(tid).col_by_key(&name.key).map(|c| c.id) {
                        Some(id) => self.schema.drop_column(tid, id, cascade)?,
                        None if *if_exists => {}
                        None => {
                            self.schema.column_id(tid, n)?;
                        }
                    }
                }
                Ok(())
            }
            Op::RenameColumn {
                old_column_name,
                new_column_name,
            } => {
                let id = self.schema.column_id(tid, old_column_name)?;
                let new = self.schema.dialect.fold(new_column_name, Kind::Column);
                let t = self.schema.table_mut(tid);
                if t.col_by_key(&new.key).is_some_and(|c| c.id != id) {
                    return Err(format!(
                        "column {} of table {} already exists",
                        new.text,
                        t.qualified()
                    ));
                }
                let c = t.col_mut(id);
                c.name = new;
                c.loc = loc.clone();
                Ok(())
            }
            Op::RenameTable { table_name } => {
                let new = match table_name {
                    sqlparser::ast::RenameTableNameKind::As(n)
                    | sqlparser::ast::RenameTableNameKind::To(n) => n,
                };
                let (s, n) = self.schema.dialect.split_object(new, Kind::Table)?;
                // `ALTER TABLE a.b RENAME TO c` keeps the schema; a qualified target is an error
                // in Postgres, a move in other databases: keep the current schema when absent.
                let schema = s.unwrap_or_else(|| self.schema.table(tid).schema.clone());
                self.schema.rename_table(tid, schema, n)?;
                self.schema.table_mut(tid).loc = loc.clone();
                Ok(())
            }
            Op::AddConstraint { constraint, .. } => {
                self.add_table_constraint(tid, constraint, loc, false)
            }
            Op::DropConstraint {
                if_exists,
                name,
                drop_behavior,
            } => {
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
                self.drop_constraint(tid, name, *if_exists, cascade)
            }
            Op::DropPrimaryKey { drop_behavior } => {
                let cascade = matches!(drop_behavior, Some(sqlparser::ast::DropBehavior::Cascade));
                let t = self.schema.table(tid);
                match t
                    .indexes
                    .iter()
                    .position(|i| i.origin == Origin::PrimaryKey)
                {
                    Some(p) => {
                        let key = t.indexes[p].name.clone();
                        self.drop_constraint_index(tid, p, &key, cascade)
                    }
                    None => Err(format!("table {} has no primary key", t.qualified())),
                }
            }
            Op::DropForeignKey { name, .. } => {
                let key = self.schema.dialect.fold(name, Kind::Constraint);
                let t = self.schema.table_mut(tid);
                if let Some(p) = t.fks.iter().position(|f| f.name.key == key.key) {
                    t.fks.remove(p);
                    return Ok(());
                }
                Err(format!(
                    "foreign key {} does not exist on table {}",
                    key.text,
                    t.qualified()
                ))
            }
            Op::DropIndex { name } => {
                let key = self.schema.dialect.fold(name, Kind::Index);
                let t = self.schema.table_mut(tid);
                match t.indexes.iter().position(|i| i.name.key == key.key) {
                    Some(p) => {
                        if t.indexes[p].origin.is_constraint() {
                            return Err(format!(
                                "cannot drop index {}: it backs a {} constraint (use ALTER TABLE ... \
                                 DROP CONSTRAINT)",
                                key.text,
                                t.indexes[p].origin.as_str()
                            ));
                        }
                        t.indexes.remove(p);
                        Ok(())
                    }
                    None => Err(format!(
                        "index {} does not exist on table {}",
                        key.text,
                        t.qualified()
                    )),
                }
            }
            Op::RenameConstraint { old_name, new_name } => {
                self.rename_constraint(tid, old_name, new_name, loc)
            }
            Op::AlterColumn { column_name, op } => {
                let id = self.schema.column_id(tid, column_name)?;
                let t = self.schema.table_mut(tid);
                let col = t.col_mut(id);
                match op {
                    AlterColumnOperation::SetNotNull => col.not_null = true,
                    AlterColumnOperation::DropNotNull => col.not_null = false,
                    AlterColumnOperation::SetDefault { .. } => col.has_default = true,
                    AlterColumnOperation::DropDefault => col.has_default = false,
                    AlterColumnOperation::SetDataType { data_type, .. } => {
                        col.data_type = type_text(data_type)
                    }
                    AlterColumnOperation::AddGenerated { .. } => col.has_default = true,
                    other => {
                        return Err(format!(
                            "unsupported ALTER COLUMN operation `{other}` on column {}",
                            col.name.text
                        ));
                    }
                }
                col.loc = loc.clone();
                Ok(())
            }
            Op::ChangeColumn {
                old_name,
                new_name,
                data_type,
                options,
                ..
            } => {
                let id = self.schema.column_id(tid, old_name)?;
                let new = self.schema.dialect.fold(new_name, Kind::Column);
                self.redefine_column(tid, id, Some(new), data_type, options, loc)?;
                self.flush_fks()
            }
            Op::ModifyColumn {
                col_name,
                data_type,
                options,
                ..
            } => {
                let id = self.schema.column_id(tid, col_name)?;
                self.redefine_column(tid, id, None, data_type, options, loc)?;
                self.flush_fks()
            }
            Op::EnableRowLevelSecurity => self.rls(tid, Some(true), None, loc),
            Op::DisableRowLevelSecurity => self.rls(tid, Some(false), None, loc),
            Op::ForceRowLevelSecurity => self.rls(tid, None, Some(true), loc),
            Op::NoForceRowLevelSecurity => self.rls(tid, None, Some(false), loc),
            // Triggers, rules, ownership, replica identity, persistence, MySQL ALTER hints:
            // none changes tables, columns, indexes, foreign keys or policies.
            Op::DisableTrigger { .. }
            | Op::EnableTrigger { .. }
            | Op::EnableAlwaysTrigger { .. }
            | Op::EnableReplicaTrigger { .. }
            | Op::DisableRule { .. }
            | Op::EnableRule { .. }
            | Op::EnableAlwaysRule { .. }
            | Op::EnableReplicaRule { .. }
            | Op::ReplicaIdentity { .. }
            | Op::OwnerTo { .. }
            | Op::SetLogged
            | Op::SetUnlogged
            | Op::Algorithm { .. }
            | Op::Lock { .. } => Ok(()),
            other => Err(format!(
                "unsupported ALTER TABLE operation `{other}` on {}: it may change the schema and \
                 is not modelled",
                self.schema.table(tid).qualified()
            )),
        }
    }

    fn rls(
        &mut self,
        tid: usize,
        enabled: Option<bool>,
        forced: Option<bool>,
        loc: &Loc,
    ) -> Res<()> {
        let t = self.schema.table_mut(tid);
        if let Some(e) = enabled {
            t.rls_enabled = e;
        }
        if let Some(f) = forced {
            t.rls_forced = f;
        }
        t.loc = loc.clone();
        Ok(())
    }

    /// MySQL `CHANGE`/`MODIFY COLUMN`: the column definition is restated in full.
    fn redefine_column(
        &mut self,
        tid: usize,
        id: u32,
        rename: Option<Name>,
        data_type: &sqlparser::ast::DataType,
        options: &[ColumnOption],
        loc: &Loc,
    ) -> Res<()> {
        if let Some(new) = &rename {
            let t = self.schema.table(tid);
            if t.col_by_key(&new.key).is_some_and(|c| c.id != id) {
                return Err(format!(
                    "column {} of table {} already exists",
                    new.text,
                    t.qualified()
                ));
            }
        }
        let in_pk = self
            .schema
            .table(tid)
            .indexes
            .iter()
            .any(|i| i.origin == Origin::PrimaryKey && i.elems.contains(&Elem::Col(id)));
        {
            let c = self.schema.table_mut(tid).col_mut(id);
            if let Some(n) = rename {
                c.name = n;
            }
            c.data_type = type_text(data_type);
            c.not_null = in_pk;
            c.has_default = false;
            c.loc = loc.clone();
        }
        let opts: Vec<(Option<&Ident>, &ColumnOption)> =
            options.iter().map(|o| (None, o)).collect();
        // A restated PRIMARY KEY on a column already in the key is not a second key.
        let opts: Vec<_> = opts
            .into_iter()
            .filter(|(_, o)| !(in_pk && matches!(o, ColumnOption::PrimaryKey(_))))
            .collect();
        self.apply_column_options(tid, id, &opts, loc)
    }

    /// `DROP CONSTRAINT name [CASCADE]`. Foreign keys that reference the columns of a dropped
    /// PRIMARY KEY/UNIQUE constraint depend on it (unless another non-partial unique index over the
    /// same columns remains): a plain drop is then an error, as in Postgres, and `CASCADE` drops
    /// those foreign keys too.
    fn drop_constraint_index(
        &mut self,
        tid: usize,
        pos: usize,
        key: &Name,
        cascade: bool,
    ) -> Res<()> {
        let t = self.schema.table(tid);
        let ix = &t.indexes[pos];
        if matches!(ix.origin, Origin::PrimaryKey | Origin::Unique) {
            let mut cols = ix.col_ids();
            cols.sort_unstable();
            let still_backed = t.indexes.iter().enumerate().any(|(j, other)| {
                let mut oc = other.col_ids();
                oc.sort_unstable();
                j != pos
                    && other.unique
                    && !other.partial
                    && other.elems.iter().all(|e| matches!(e, Elem::Col(_)))
                    && oc == cols
            });
            let deps = if still_backed {
                Vec::new()
            } else {
                self.schema.fks_referencing_key(tid, &cols)
            };
            if let Some((dep_tid, fk)) = deps.first()
                && !cascade
            {
                return Err(format!(
                    "cannot drop constraint {} on table {}: foreign key {} of table {} depends on it (use CASCADE)",
                    key.text,
                    t.qualified(),
                    fk.text,
                    self.schema.table(*dep_tid).qualified()
                ));
            }
            for (dep_tid, fk) in deps {
                self.schema.table_mut(dep_tid).fks.retain(|f| f.name != fk);
            }
        }
        self.schema.table_mut(tid).indexes.remove(pos);
        Ok(())
    }

    fn drop_constraint(
        &mut self,
        tid: usize,
        name: &Ident,
        if_exists: bool,
        cascade: bool,
    ) -> Res<()> {
        let key = self.schema.dialect.fold(name, Kind::Constraint);
        let t = self.schema.table(tid);
        if let Some(p) = t
            .indexes
            .iter()
            .position(|i| i.origin.is_constraint() && i.name.key == key.key)
        {
            return self.drop_constraint_index(tid, p, &key, cascade);
        }
        let t = self.schema.table_mut(tid);
        if let Some(p) = t.fks.iter().position(|f| f.name.key == key.key) {
            t.fks.remove(p);
            return Ok(());
        }
        if t.other_constraints.remove(&key.key) {
            return Ok(());
        }
        if if_exists || t.anonymous_constraints > 0 {
            // An unnamed CHECK may carry the name; it changes no emitted fact either way.
            return Ok(());
        }
        Err(format!(
            "constraint {} does not exist on table {}",
            key.text,
            t.qualified()
        ))
    }

    fn rename_constraint(&mut self, tid: usize, old: &Ident, new: &Ident, loc: &Loc) -> Res<()> {
        let o = self.schema.dialect.fold(old, Kind::Constraint);
        let n = self.schema.dialect.fold(new, Kind::Constraint);
        let t = self.schema.table_mut(tid);
        if t.constraint_taken(&n.key) {
            return Err(format!("constraint {} already exists", n.text));
        }
        if let Some(i) = t
            .indexes
            .iter_mut()
            .find(|i| i.origin.is_constraint() && i.name.key == o.key)
        {
            i.name = n;
            i.loc = loc.clone();
            return Ok(());
        }
        if let Some(f) = t.fks.iter_mut().find(|f| f.name.key == o.key) {
            f.name = n;
            f.loc = loc.clone();
            return Ok(());
        }
        if t.other_constraints.remove(&o.key) {
            t.other_constraints.insert(n.key);
            return Ok(());
        }
        Err(format!(
            "constraint {} does not exist on table {}",
            o.text,
            t.qualified()
        ))
    }
}

/// A column type as text: lower-cased (`VARCHAR(255)` becomes `varchar(255)`), unless it holds
/// a quoted identifier or a string literal (enum values), whose case matters.
fn type_text(t: &sqlparser::ast::DataType) -> String {
    let s = t.to_string();
    if s.contains(['"', '\'', '`']) {
        s
    } else {
        s.to_ascii_lowercase()
    }
}

fn is_search_path(name: &ObjectName) -> bool {
    name.0.len() == 1
        && name.0[0]
            .as_ident()
            .is_some_and(|i| i.value.eq_ignore_ascii_case("search_path"))
}

/// Statements that cannot change a table, column, index, foreign key or policy (or whose
/// effect is a declared blind spot: views, functions and trigger bodies, `DO` blocks).
fn is_schema_neutral(s: &Statement) -> bool {
    use Statement as S;
    matches!(
        s,
        S::Analyze(_)
            | S::Truncate(_)
            | S::Insert(_)
            | S::Update(_)
            | S::Delete(_)
            | S::Merge(_)
            | S::Copy { .. }
            | S::Call(_)
            | S::CreateView(_)
            | S::AlterView(_)
            | S::RefreshMaterializedView(_)
            | S::CreateRole(_)
            | S::AlterRole { .. }
            | S::CreateExtension(_)
            | S::DropExtension(_)
            | S::CreateFunction(_)
            | S::DropFunction(_)
            | S::CreateProcedure { .. }
            | S::DropProcedure { .. }
            | S::AlterFunction { .. }
            | S::CreateTrigger(_)
            | S::DropTrigger(_)
            | S::AlterTrigger(_)
            | S::CreateRule(_)
            | S::DropRule(_)
            | S::Comment { .. }
            | S::StartTransaction { .. }
            | S::Savepoint { .. }
            | S::ReleaseSavepoint { .. }
            | S::Grant(_)
            | S::Revoke(_)
            | S::GrantRole(_)
            | S::RevokeRole(_)
            | S::AlterDefaultPrivileges(_)
            | S::CreateSequence { .. }
            | S::CreateType { .. }
            | S::AlterType(_)
            | S::CreateDomain(_)
            | S::DropDomain(_)
            | S::CreateSchema { .. }
            | S::CreateDatabase { .. }
            | S::CreateCollation(_)
            | S::AlterCollation(_)
            | S::Discard { .. }
            | S::Vacuum(_)
            | S::Explain { .. }
            | S::ExplainTable { .. }
            | S::Prepare { .. }
            | S::Deallocate { .. }
            | S::LISTEN { .. }
            | S::UNLISTEN { .. }
            | S::NOTIFY { .. }
            | S::Lock(_)
            | S::LockTables { .. }
            | S::UnlockTables
            | S::ShowFunctions { .. }
            | S::ShowVariable { .. }
            | S::ShowStatus { .. }
            | S::ShowVariables { .. }
            | S::ShowCreate { .. }
            | S::ShowColumns { .. }
            | S::ShowTables { .. }
            | S::ShowCollation { .. }
            | S::ShowDatabases { .. }
            | S::ShowSchemas { .. }
            | S::ShowViews { .. }
            | S::Declare { .. }
            | S::Fetch { .. }
            | S::Close { .. }
            | S::Pragma { .. }
            | S::Kill { .. }
            | S::Flush { .. }
            | S::OptimizeTable { .. }
            | S::CreateUser(_)
            | S::AlterUser(_)
            | S::Raise(_)
            | S::Assert { .. }
    )
}
