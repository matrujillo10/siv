//! A project's disposable extraction cache and durable, local manual inputs.
//! Each handle writes only to main. When both exist, TEMP views give reads (including
//! collision checks, stats, projection and attribution) one logical set of facts.
use super::{FactStore, INGEST_APPLICATION_ID};
use crate::{Result, StoreError};
use rusqlite::TransactionBehavior;
use std::path::{Path, PathBuf};

impl FactStore {
    pub fn ingest_db_path(root: &Path) -> PathBuf {
        root.join(".siv/data/ingest.db")
    }

    /// Open the automatic writer. Never used for governance's isolated stores.
    pub fn open_project(root: &Path) -> Result<Self> {
        let cache = Self::open(&Self::default_db_path(root))?;
        let path = Self::ingest_db_path(root);
        if cache.has_manual()? {
            cache.check_unconfigured_manual_collisions(&[])?;
            let mut durable = Self::open_kind(&path, INGEST_APPLICATION_ID)?;
            durable.move_legacy(&Self::default_db_path(root))?;
        }
        if exists(&path)? {
            cache.attach_inputs(&path, INGEST_APPLICATION_ID)?;
        }
        Ok(cache)
    }

    /// Run extraction against an empty transient store with the durable inputs
    /// attached. Never populate or read automatic scopes from the project cache.
    pub fn open_uncached_project(root: &Path) -> Result<Self> {
        let path = Self::default_db_path(root);
        if exists(&path)? {
            // Older projects may still keep authoritative manual inputs inside
            // the disposable database. Check only their metadata read-only.
            let legacy_manual = || -> Result<bool> {
                let legacy = Self {
                    conn: rusqlite::Connection::open_with_flags(
                        &path,
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                    )?,
                };
                Ok(legacy.has_cache_table()? && legacy.has_manual()?)
            };
            if legacy_manual().map_err(|err| StoreError::ManualMigration(format!(
                "cannot check {} for manual inputs: {err}. Back up the store and restore it before retrying",
                path.display(),
            )))? {
                Self::open_project(root)?; // Existing collision-safe manual migration.
            }
        }
        let store = Self::open_temporary()?;
        let path = Self::ingest_db_path(root);
        if exists(&path)? {
            store.attach_inputs(&path, INGEST_APPLICATION_ID)?;
        }
        Ok(store)
    }

    /// Disposable snapshot store, independent of project-local state.
    pub fn open_temporary() -> Result<Self> {
        // An empty SQLite filename requests a private temporary database.
        // SQLite can spill pages to disk for large runs and removes it on close.
        let store = Self {
            conn: rusqlite::Connection::open("")?,
        };
        store.init_schema("<uncached>", super::SIV_APPLICATION_ID)?;
        Ok(store)
    }

    /// Open the manual writer. Ingestion alone never creates an extraction cache.
    pub fn open_ingest(root: &Path) -> Result<Self> {
        let path = Self::default_db_path(root);
        let has_cache = exists(&path)?;
        if has_cache {
            // Resolve any legacy rows before accepting new input for the same scope.
            Self::open_project(root)?;
        }
        let store = Self::open_kind(&Self::ingest_db_path(root), INGEST_APPLICATION_ID)?;
        if has_cache {
            store.attach_inputs(&path, super::SIV_APPLICATION_ID)?;
        }
        Ok(store)
    }

    pub(super) fn has_manual(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.cache_entries WHERE extractor_version='manual')",
            [],
            |row| row.get(0),
        )?)
    }

    fn attach_inputs(&self, path: &Path, expected_id: i32) -> Result<()> {
        self.conn
            .execute("ATTACH DATABASE ?1 AS inputs", [path.to_string_lossy()])?;
        let id: i32 = self
            .conn
            .query_row("PRAGMA inputs.application_id", [], |r| r.get(0))?;
        let found = self
            .conn
            .query_row("PRAGMA inputs.user_version", [], |r| r.get(0))?;
        if id != expected_id || found != super::CACHE_SCHEMA_VERSION {
            return Err(StoreError::IncompatibleSchema {
                location: path.display().to_string(),
                found,
                supported: super::CACHE_SCHEMA_VERSION,
                reason: "unexpected schema or store kind; refusing to rebuild or ignore inputs"
                    .into(),
            });
        }
        self.conn.execute_batch("
            CREATE TEMP VIEW cache_entries AS SELECT * FROM main.cache_entries UNION ALL SELECT * FROM inputs.cache_entries;
            CREATE TEMP VIEW raw_entities AS SELECT * FROM main.raw_entities UNION ALL SELECT * FROM inputs.raw_entities;
            CREATE TEMP VIEW raw_relations AS SELECT * FROM main.raw_relations UNION ALL SELECT * FROM inputs.raw_relations;
        ")?;
        Ok(())
    }

    /// WAL does not promise crash atomicity across files. Commit the durable copy
    /// first, then retire only matching scopes. A retry after interruption skips
    /// scopes already copied (including repeated relations and empty scopes).
    fn move_legacy(&mut self, path: &Path) -> Result<()> {
        self.conn
            .execute("ATTACH DATABASE ?1 AS legacy", [path.to_string_lossy()])?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("
            CREATE TEMP TABLE migrating AS
              SELECT * FROM legacy.cache_entries WHERE extractor_version='manual';
            CREATE UNIQUE INDEX temp.migrating_keys ON migrating(extractor_id,scope_key);
            INSERT INTO main.raw_entities
              SELECT r.* FROM legacy.raw_entities r JOIN migrating USING(extractor_id,scope_key)
              LEFT JOIN main.cache_entries d USING(extractor_id,scope_key) WHERE d.extractor_id IS NULL;
            INSERT INTO main.raw_relations
              SELECT r.* FROM legacy.raw_relations r JOIN migrating USING(extractor_id,scope_key)
              LEFT JOIN main.cache_entries d USING(extractor_id,scope_key) WHERE d.extractor_id IS NULL;
            INSERT OR IGNORE INTO main.cache_entries SELECT * FROM migrating;
        ")?;
        let conflict: bool = tx.query_row(
            "SELECT EXISTS(SELECT * FROM migrating EXCEPT SELECT * FROM main.cache_entries)",
            [],
            |r| r.get(0),
        )?;
        if conflict {
            return Err(StoreError::ManualMigration(
                "scope already exists with different content in ingest.db; both stores preserved"
                    .into(),
            ));
        }
        tx.commit()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed: bool = tx.query_row(
            "SELECT EXISTS(SELECT * FROM migrating EXCEPT SELECT * FROM legacy.cache_entries)
                 OR EXISTS(SELECT * FROM migrating EXCEPT SELECT * FROM main.cache_entries)",
            [],
            |r| r.get(0),
        )?;
        if changed {
            return Err(StoreError::ManualMigration(
                "concurrent edits; retry migration".into(),
            ));
        }
        tx.execute_batch("
            DELETE FROM legacy.raw_entities WHERE (extractor_id,scope_key) IN (SELECT extractor_id,scope_key FROM migrating);
            DELETE FROM legacy.raw_relations WHERE (extractor_id,scope_key) IN (SELECT extractor_id,scope_key FROM migrating);
            DELETE FROM legacy.cache_entries WHERE extractor_version='manual' AND (extractor_id,scope_key) IN (SELECT extractor_id,scope_key FROM migrating);
        ")?;
        tx.commit()?;
        Ok(())
    }
}

fn exists(path: &Path) -> Result<bool> {
    path.try_exists().map_err(|source| StoreError::Io {
        path: path.to_owned(),
        source,
    })
}
