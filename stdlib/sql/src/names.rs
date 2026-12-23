//! Dialect choice, identifier folding and ID escaping.

use sqlparser::ast::{Ident, ObjectName};
use sqlparser::dialect::{Dialect, GenericDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect};

/// The SQL dialect a payload selects with `options.dialect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    Postgres,
    MySql,
    Sqlite,
    Generic,
}

/// Which namespace an identifier lives in (MySQL folds some and not others).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Schema,
    Table,
    Column,
    Index,
    Constraint,
    Policy,
}

/// An identifier: the spelling to show (`text`) and the key to compare and build IDs from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Name {
    pub text: String,
    pub key: String,
}

impl Name {
    /// A name whose spelling is also its key (synthesized names).
    pub fn exact(s: impl Into<String>) -> Self {
        let s = s.into();
        Name {
            key: s.clone(),
            text: s,
        }
    }
}

impl SqlDialect {
    pub const ALL: [&'static str; 4] = ["postgres", "mysql", "sqlite", "generic"];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "postgres" => Some(Self::Postgres),
            "mysql" => Some(Self::MySql),
            "sqlite" => Some(Self::Sqlite),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    pub fn parser_dialect(self) -> Box<dyn Dialect> {
        match self {
            Self::Postgres => Box::new(PostgreSqlDialect {}),
            Self::MySql => Box::new(MySqlDialect {}),
            Self::Sqlite => Box::new(SQLiteDialect {}),
            Self::Generic => Box::new(GenericDialect {}),
        }
    }

    /// The schema unqualified names live in when `options.default_schema` is absent.
    pub fn default_schema(self) -> &'static str {
        match self {
            Self::Postgres => "public",
            Self::Sqlite => "main",
            Self::MySql | Self::Generic => "default",
        }
    }

    /// Case rules (ASCII only, as the databases themselves fold):
    /// - Postgres: an unquoted identifier folds to lower case; a quoted one is verbatim; both
    ///   compare exactly.
    /// - MySQL: schemas and tables compare exactly (the Linux default); columns, indexes and
    ///   constraints compare case-insensitively and keep their spelling.
    /// - SQLite and generic: everything compares case-insensitively and keeps its spelling.
    pub fn fold(self, id: &Ident, kind: Kind) -> Name {
        let v = &id.value;
        match self {
            Self::Postgres => {
                let s = if id.quote_style.is_some() {
                    v.clone()
                } else {
                    v.to_ascii_lowercase()
                };
                Name::exact(s)
            }
            Self::MySql if matches!(kind, Kind::Schema | Kind::Table) => Name::exact(v.clone()),
            Self::MySql | Self::Sqlite | Self::Generic => Name {
                text: v.clone(),
                key: v.to_ascii_lowercase(),
            },
        }
    }

    /// `[schema.]name` of an object name; three or more parts are an error (the caller
    /// reports it with a location).
    pub fn split_object(
        self,
        name: &ObjectName,
        kind: Kind,
    ) -> Result<(Option<Name>, Name), String> {
        let mut idents = Vec::new();
        for part in &name.0 {
            match part.as_ident() {
                Some(i) => idents.push(i),
                None => return Err(format!("unsupported object name `{name}`")),
            }
        }
        match idents.as_slice() {
            [n] => Ok((None, self.fold(n, kind))),
            [s, n] => Ok((Some(self.fold(s, Kind::Schema)), self.fold(n, kind))),
            _ => Err(format!(
                "unsupported object name `{name}` (only `name` and `schema.name` are modelled)"
            )),
        }
    }
}

/// Escapes one identifier for use inside an entity ID: letters, digits, `_`, `$` and `-`
/// stay, everything else (notably `.`, `#`, `:`, `%`, spaces) becomes `%XX` per UTF-8 byte, so
/// IDs are unambiguous and unique per identifier.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_alphanumeric() || matches!(c, '_' | '$' | '-') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(v: &str, quoted: bool) -> Ident {
        if quoted {
            Ident::with_quote('"', v)
        } else {
            Ident::new(v)
        }
    }

    #[test]
    fn postgres_folds_unquoted_only() {
        let d = SqlDialect::Postgres;
        assert_eq!(d.fold(&id("Users", false), Kind::Table).key, "users");
        assert_eq!(d.fold(&id("Users", true), Kind::Table).key, "Users");
        assert_ne!(
            d.fold(&id("Users", true), Kind::Table),
            d.fold(&id("users", false), Kind::Table)
        );
    }

    #[test]
    fn mysql_tables_are_case_sensitive_columns_are_not() {
        let d = SqlDialect::MySql;
        assert_eq!(d.fold(&id("Users", false), Kind::Table).key, "Users");
        let c = d.fold(&id("Email", false), Kind::Column);
        assert_eq!((c.text.as_str(), c.key.as_str()), ("Email", "email"));
    }

    #[test]
    fn sqlite_is_case_insensitive_and_keeps_spelling() {
        let n = SqlDialect::Sqlite.fold(&id("Users", true), Kind::Table);
        assert_eq!((n.text.as_str(), n.key.as_str()), ("Users", "users"));
    }

    #[test]
    fn escape_is_unambiguous() {
        assert_eq!(escape("users"), "users");
        assert_eq!(escape("a.b#c"), "a%2Eb%23c");
        assert_eq!(escape("a b"), "a%20b");
        assert_ne!(escape("a.b"), escape("a%2Eb"));
    }
}
