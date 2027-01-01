mod temporal;
use crate::error::{Result, StoreError};
use crate::fingerprint::hex_encode;
use crate::walk::{FilePatterns, walk_scope_files_with_patterns};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use siv_ir::fact::FactRecord;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// On-disk schema version of the Fact Store, stored in `PRAGMA user_version`.
///
/// Policy (the cache is derived data, so a stale one is rebuilt rather than migrated, but never
/// silently misread):
/// * equal: used as is;
/// * older siv-written store (including the unversioned v0 layout): the cache tables are dropped
///   and recreated under a `notice:` on stderr. Extractor facts are re-extracted by the next
///   `siv run`. Refuse destructive upgrades of durable or legacy manual data;
/// * newer than this binary: refused with [`StoreError::IncompatibleSchema`], never downgraded
///   in place (another, newer `siv` may still be using the file);
/// * not a siv store (`application_id` of another application, or an unrelated database that
///   only happens to carry a `user_version`): refused with [`StoreError::IncompatibleSchema`].
pub const CACHE_SCHEMA_VERSION: i32 = 2;

/// `PRAGMA application_id` stamped on every Fact Store (`"SIVF"`), so a foreign SQLite file that
/// merely carries a `user_version` is never mistaken for one.
const SIV_APPLICATION_ID: i32 = 0x5349_5646;
const INGEST_APPLICATION_ID: i32 = 0x5349_5649; // SIVI, never a rebuildable cache
mod digests;
pub use digests::FactDigests;
mod project;

/// How long a connection waits for a lock held by another connection before failing with
/// `SQLITE_BUSY` (two `siv` processes on the same project, an editor plugin, ...).
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactStoreStats {
    pub total_entities: usize,
    pub total_relations: usize,
    pub entities_by_type: BTreeMap<String, usize>,
    pub entities_by_extractor: BTreeMap<String, usize>,
    pub relations_by_name: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntity {
    pub extractor_id: String,
    pub scope_key: String,
    pub id: String,
    pub fact_type: String,
    pub attrs: BTreeMap<String, serde_json::Value>,
    pub source_file: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRelation {
    pub extractor_id: String,
    pub scope_key: String,
    pub name: String,
    pub from_id: String,
    pub to_ids: Vec<String>,
    pub source_file: String,
    pub line: usize,
}

/// Compute a bounded diff only on failure. Raw values can contain private source text.
fn payload_difference(first: (&str, &str), second: (&str, &str)) -> String {
    if first.0 != second.0 {
        return "different entity types".into();
    }
    let attrs = |text: &str| serde_json::from_str::<BTreeMap<String, serde_json::Value>>(text);
    let (Ok(a), Ok(b)) = (attrs(first.1), attrs(second.1)) else {
        return "invalid attribute encoding".into();
    };
    let keys = a
        .keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>();
    let mut changed = keys.into_iter().filter(|key| a.get(*key) != b.get(*key));
    let names: Vec<_> = changed
        .by_ref()
        .take(5)
        .map(|k| k.chars().take(64).collect::<String>())
        .collect();
    if names.is_empty() {
        return "different attribute encoding".into();
    }
    let suffix = if changed.next().is_some() {
        ", …"
    } else {
        ""
    };
    format!("changed attributes: {}{suffix}", names.join(", "))
}

/// Embedded SQLite incremental Fact Store (`.siv/cache/facts.db`, ADR-004).
pub struct FactStore {
    conn: Connection,
}

impl FactStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        Self::open_kind(db_path, SIV_APPLICATION_ID)
    }

    fn open_kind(db_path: &Path, kind: i32) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let conn = Connection::open(db_path)?;
        let store = Self { conn };
        store.init_schema(&db_path.display().to_string(), kind)?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.init_schema("<in-memory>", SIV_APPLICATION_ID)?;
        Ok(store)
    }

    pub fn default_db_path(project_root: &Path) -> PathBuf {
        project_root.join(".siv/cache/facts.db")
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    fn init_schema(&self, location: &str, kind: i32) -> Result<()> {
        // First thing on every connection: contending connections wait instead of failing.
        self.conn.busy_timeout(BUSY_TIMEOUT)?;
        self.conn.pragma_update(None, "foreign_keys", true)?;

        // The version check and any rebuild run in one write transaction, so two processes that
        // open the same store concurrently serialize instead of racing (second one waits on
        // `busy_timeout`, then sees the finished schema).
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match self.check_and_create_schema(location, kind) {
            Ok(()) => self.conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        // Only once the file is known to be a (now current) siv store: switching the journal mode
        // rewrites the database header, which must never happen to a file that is refused above.
        self.conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        self.conn.pragma_update(
            None,
            "synchronous",
            if kind == INGEST_APPLICATION_ID {
                "FULL"
            } else {
                "NORMAL"
            },
        )?;
        Ok(())
    }

    fn has_cache_table(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'cache_entries')",
            [],
            |row| row.get(0),
        )?)
    }

    fn check_and_create_schema(&self, location: &str, kind: i32) -> Result<()> {
        let current_ver: i32 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let app_id: i32 = self
            .conn
            .query_row("PRAGMA application_id", [], |row| row.get(0))?;
        let has_cache_table = self.has_cache_table()?;
        let has_any_table: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table')",
            [],
            |row| row.get(0),
        )?;

        let incompatible = |reason: String| StoreError::IncompatibleSchema {
            location: location.to_string(),
            found: current_ver,
            supported: CACHE_SCHEMA_VERSION,
            reason,
        };

        // Stores written before `application_id` was stamped carry 0; they are recognised by
        // their `cache_entries` table. Anything else with another application id is foreign.
        if app_id != kind && (app_id != 0 || (kind == INGEST_APPLICATION_ID && has_any_table)) {
            return Err(incompatible(format!(
                "it belongs to another application or store (application_id {app_id:#x}), not a siv Fact Store of this kind"
            )));
        }
        let is_siv_store = app_id == kind || has_cache_table;
        if !is_siv_store && (current_ver != 0 || has_any_table) {
            return Err(incompatible(
                "it is an existing SQLite database that is not a siv Fact Store".to_string(),
            ));
        }

        if current_ver > CACHE_SCHEMA_VERSION {
            return Err(incompatible(
                "it was written by a newer siv; upgrade siv".to_string(),
            ));
        }
        if current_ver != CACHE_SCHEMA_VERSION && is_siv_store {
            if kind == INGEST_APPLICATION_ID || (has_cache_table && self.has_manual()?) {
                return Err(incompatible(
                    "manual facts require migration; back up this store before upgrading".into(),
                ));
            }
            eprintln!(
                "notice: rebuilding Fact Store cache schema from v{current_ver} to v{CACHE_SCHEMA_VERSION} in {location} (re-run extractors)"
            );
            self.conn.execute_batch(
                r#"
                DROP TABLE IF EXISTS l1_consistency;
                DROP TABLE IF EXISTS verification;
                DROP TABLE IF EXISTS temporal_batches;
                DROP TABLE IF EXISTS verification_witnesses;
                DROP TABLE IF EXISTS cache_entries;
                DROP TABLE IF EXISTS raw_entities;
                DROP TABLE IF EXISTS raw_relations;
                "#,
            )?;
        }

        // Additive on existing v2 caches. Never write proof markers to durable manual input.
        if kind == SIV_APPLICATION_ID {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS l1_consistency (
                slot INTEGER PRIMARY KEY CHECK (slot = 1), digest TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS verification_witnesses (
                slot INTEGER PRIMARY KEY CHECK (slot = 1),
                digest TEXT NOT NULL, payload BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS verification (
                slot INTEGER PRIMARY KEY CHECK (slot = 1),
                digest TEXT NOT NULL, payload BLOB NOT NULL
            )",
            )?;
        }
        self.conn.execute_batch(&format!(
            r#"
            CREATE TABLE IF NOT EXISTS cache_entries (
                extractor_id TEXT NOT NULL,
                extractor_version TEXT NOT NULL,
                scope_key TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                PRIMARY KEY (extractor_id, extractor_version, scope_key)
            );

            CREATE TABLE IF NOT EXISTS raw_entities (
                extractor_id TEXT NOT NULL,
                scope_key TEXT NOT NULL,
                id TEXT NOT NULL,
                fact_type TEXT NOT NULL,
                attrs_json TEXT NOT NULL,
                source_file TEXT NOT NULL,
                line INTEGER NOT NULL,
                PRIMARY KEY (extractor_id, scope_key, id)
            );
            CREATE INDEX IF NOT EXISTS idx_raw_entities_type ON raw_entities (fact_type);
            CREATE INDEX IF NOT EXISTS idx_raw_entities_scope ON raw_entities (extractor_id, scope_key);
            CREATE INDEX IF NOT EXISTS idx_raw_entities_extractor_id ON raw_entities (extractor_id, id);

            CREATE TABLE IF NOT EXISTS raw_relations (
                extractor_id TEXT NOT NULL,
                scope_key TEXT NOT NULL,
                name TEXT NOT NULL,
                from_id TEXT NOT NULL,
                to_json TEXT NOT NULL,
                source_file TEXT NOT NULL,
                line INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_raw_relations_name ON raw_relations (name, from_id);
            CREATE INDEX IF NOT EXISTS idx_raw_relations_scope ON raw_relations (extractor_id, scope_key);

            CREATE INDEX IF NOT EXISTS idx_manual_scopes ON cache_entries(extractor_id, scope_key)
            WHERE extractor_version = 'manual';
            PRAGMA application_id = {kind};
            PRAGMA user_version = {CACHE_SCHEMA_VERSION};
            "#
        ))?;
        if kind == SIV_APPLICATION_ID {
            // Scope retirement, replacement, invalidation and cache clear all
            // remove the child in the same transaction as the parent.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS temporal_batches (
                    extractor_id TEXT NOT NULL, extractor_version TEXT NOT NULL,
                    scope_key TEXT NOT NULL, history BLOB NOT NULL, checksum TEXT NOT NULL,
                    PRIMARY KEY (extractor_id, scope_key),
                    FOREIGN KEY (extractor_id, extractor_version, scope_key)
                      REFERENCES cache_entries(extractor_id, extractor_version, scope_key)
                      ON DELETE CASCADE
                );",
            )?;
        }
        Ok(())
    }

    pub fn clear_all(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM main.l1_consistency", [])?;
        tx.execute("DELETE FROM main.verification", [])?;
        tx.execute("DELETE FROM main.verification_witnesses", [])?;
        tx.execute("DELETE FROM main.cache_entries", [])?;
        tx.execute("DELETE FROM main.raw_entities", [])?;
        tx.execute("DELETE FROM main.raw_relations", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear_extractor(&mut self, extractor_id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM main.cache_entries WHERE extractor_id = ?1",
            params![extractor_id],
        )?;
        tx.execute(
            "DELETE FROM main.raw_entities WHERE extractor_id = ?1",
            params![extractor_id],
        )?;
        tx.execute(
            "DELETE FROM main.raw_relations WHERE extractor_id = ?1",
            params![extractor_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Removes only non-manual cached scopes for `extractor_id`, preserving any `manual`
    /// `siv ingest` scopes on distinct `scope_key`s even if they share the same `extractor_id`.
    /// Fails closed with [`StoreError::ManualScopeCollision`] without modifying SQLite if any
    /// non-manual scope shares an exact `(extractor_id, scope_key)` with a `manual` entry.
    pub fn clear_non_manual_extractor(&mut self, extractor_id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        clear_non_manual_extractor_in_tx(&tx, extractor_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Checks (read-only) whether any unconfigured extractor (an extractor with non-manual cached
    /// scopes that is not in `active_extractors`) has a historical exact `(extractor_id, scope_key)`
    /// collision with a `manual` (`siv ingest`) entry.
    pub fn check_unconfigured_manual_collisions(&self, active_extractors: &[&str]) -> Result<()> {
        let active: HashSet<&str> = active_extractors.iter().copied().collect();
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT m.extractor_id, m.scope_key
             FROM cache_entries m
             JOIN cache_entries a
               ON m.extractor_id = a.extractor_id
              AND m.scope_key = a.scope_key
             WHERE m.extractor_version = 'manual'
               AND a.extractor_version != 'manual'
             ORDER BY m.extractor_id, m.scope_key",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for r in rows {
            let (ext_id, scope) = r?;
            if !active.contains(ext_id.as_str()) {
                return Err(StoreError::ManualScopeCollision {
                    extractor: ext_id,
                    scope,
                });
            }
        }
        Ok(())
    }

    /// Removes cached facts from CLI extractors that are no longer configured in `runtime.toml`
    /// in a single ACID transaction. Manual `siv ingest` records (`extractor_version = 'manual'`)
    /// are preserved unless explicitly cleared; any exact `(extractor_id, scope_key)` collision
    /// between a removed automatic extractor and a `manual` scope fails closed without deleting
    /// any rows.
    pub fn prune_unconfigured_extractors(&mut self, active_extractors: &[&str]) -> Result<()> {
        let active: HashSet<&str> = active_extractors.iter().copied().collect();
        let tx = self.conn.transaction()?;
        let stored: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT extractor_id FROM cache_entries \
                 WHERE extractor_version != 'manual' \
                 ORDER BY extractor_id",
            )?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };

        for ext_id in stored {
            if !active.contains(ext_id.as_str()) {
                clear_non_manual_extractor_in_tx(&tx, &ext_id)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn stats(&self) -> Result<FactStoreStats> {
        let mut entities_by_type: BTreeMap<String, usize> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT fact_type, COUNT(*)
                 FROM (
                     SELECT MIN(fact_type) AS fact_type
                     FROM raw_entities
                     GROUP BY extractor_id, id
                 )
                 GROUP BY fact_type",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as usize,
                ))
            })?;
            for r in rows {
                let (ty, count) = r?;
                entities_by_type.insert(ty, count);
            }
        }

        let mut entities_by_extractor: BTreeMap<String, usize> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT extractor_id, COUNT(DISTINCT id)
                 FROM raw_entities
                 GROUP BY extractor_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as usize,
                ))
            })?;
            for r in rows {
                let (ext, count) = r?;
                entities_by_extractor.insert(ext, count);
            }
        }

        let mut relations_by_name: BTreeMap<String, usize> = BTreeMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT name, COUNT(*) FROM raw_relations GROUP BY name")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as usize,
                ))
            })?;
            for r in rows {
                let (name, count) = r?;
                relations_by_name.insert(name, count);
            }
        }

        Ok(FactStoreStats {
            total_entities: entities_by_extractor.values().sum(),
            total_relations: relations_by_name.values().sum(),
            entities_by_type,
            entities_by_extractor,
            relations_by_name,
        })
    }

    /// Checks the exact cache entry. Automatic extraction also checks for historical
    /// competing versions of this scope, because raw facts have no version column.
    pub fn is_cached(
        &self,
        extractor_id: &str,
        extractor_version: &str,
        scope_key: &str,
        content_hash: &str,
    ) -> Result<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT content_hash FROM cache_entries WHERE extractor_id = ?1 AND extractor_version = ?2 AND scope_key = ?3",
        )?;
        let mut rows = stmt.query(params![extractor_id, extractor_version, scope_key])?;
        if let Some(row) = rows.next()? {
            let stored: String = row.get(0)?;
            Ok(stored == content_hash)
        } else {
            Ok(false)
        }
    }

    /// Read one extractor's cache in one pass. A scope with any competing
    /// version must refresh because all versions share the same raw facts.
    pub(crate) fn automatic_scope_hashes(
        &self,
        extractor_id: &str,
        version: &str,
    ) -> Result<HashMap<String, Option<String>>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT scope_key, CASE WHEN extractor_version = ?2 THEN content_hash END
             FROM cache_entries WHERE extractor_id = ?1 AND extractor_version != 'manual'",
        )?;
        let mut rows = stmt.query(params![extractor_id, version])?;
        let mut hashes = HashMap::new();
        while let Some(row) = rows.next()? {
            // A second row for the key necessarily has a different version.
            hashes
                .entry(row.get(0)?)
                .and_modify(|h| *h = None)
                .or_insert(row.get(1)?);
        }
        Ok(hashes)
    }

    /// Returns the distinct `scope_key` values currently cached for `extractor_id`, excluding
    /// manual `siv ingest` scopes (`extractor_version = 'manual'`).
    pub fn non_manual_scope_keys(&self, extractor_id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT scope_key FROM cache_entries \
             WHERE extractor_id = ?1 AND extractor_version != 'manual' \
             ORDER BY scope_key",
        )?;
        let rows = stmt.query_map(params![extractor_id], |row| row.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Returns the distinct `scope_key` values stored by manual `siv ingest` for `extractor_id`.
    pub fn manual_scope_keys(&self, extractor_id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT scope_key FROM cache_entries \
             WHERE extractor_id = ?1 AND extractor_version = 'manual' \
             ORDER BY scope_key",
        )?;
        let rows = stmt.query_map(params![extractor_id], |row| row.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Checks (read-only) that no active automatic scope in `active_scopes` collides with a
    /// `manual` (`siv ingest`) scope for `extractor_id`, and that no pre-existing historical
    /// cache row shares the exact `(extractor_id, scope_key)` between `manual` and non-manual
    /// entries.
    pub fn check_automatic_manual_collisions(
        &self,
        extractor_id: &str,
        active_scopes: &[&str],
    ) -> Result<()> {
        let manual = self.manual_scope_keys(extractor_id)?;
        if manual.is_empty() {
            return Ok(());
        }
        let manual_set: HashSet<&str> = manual.iter().map(String::as_str).collect();
        let mut sorted_active: Vec<&str> = active_scopes.to_vec();
        sorted_active.sort_unstable();
        for scope in sorted_active {
            if manual_set.contains(scope) {
                return Err(StoreError::ManualScopeCollision {
                    extractor: extractor_id.to_string(),
                    scope: scope.to_string(),
                });
            }
        }
        for scope in self.non_manual_scope_keys(extractor_id)? {
            if manual_set.contains(scope.as_str()) {
                return Err(StoreError::ManualScopeCollision {
                    extractor: extractor_id.to_string(),
                    scope,
                });
            }
        }
        Ok(())
    }

    /// Surgically replaces all facts belonging to `(extractor_id, scope_key)` inside one ACID transaction.
    pub fn replace_scope_facts(
        &mut self,
        extractor_id: &str,
        extractor_version: &str,
        scope_key: &str,
        content_hash: &str,
        records: &[FactRecord],
    ) -> Result<(usize, usize)> {
        self.replace_scopes_batch(
            extractor_id,
            extractor_version,
            &[(scope_key, content_hash, records)],
        )
    }

    /// Atomically replaces all dirty scopes for `extractor_id` in one ACID transaction:
    /// clears every dirty scope first (so moving an entity between two files never collides with
    /// stale rows), inserts all new facts (rejecting conflicting duplicates within a scope), and
    /// validates cross-scope payload consistency once at the end via a single set-based query.
    pub fn replace_scopes_batch(
        &mut self,
        extractor_id: &str,
        extractor_version: &str,
        batches: &[(&str, &str, &[FactRecord])],
    ) -> Result<(usize, usize)> {
        self.replace_scopes_batch_inner(extractor_id, extractor_version, batches, None, &[])
    }

    /// Atomically prunes missing/stale-version non-manual scopes for `extractor_id` and replaces
    /// all dirty scopes in a single ACID transaction, so a failed or colliding extraction never
    /// wipes previously cached facts.
    pub fn replace_scopes_and_prune(
        &mut self,
        extractor_id: &str,
        extractor_version: &str,
        batches: &[(&str, &str, &[FactRecord])],
        active_scopes: &[String],
    ) -> Result<(usize, usize)> {
        self.replace_scopes_batch_inner(
            extractor_id,
            extractor_version,
            batches,
            Some(active_scopes),
            &[],
        )
    }

    fn replace_scopes_batch_inner(
        &mut self,
        extractor_id: &str,
        extractor_version: &str,
        batches: &[(&str, &str, &[FactRecord])],
        active_scopes: Option<&[String]>,
        temporal: &[&crate::extractor::TemporalScope],
    ) -> Result<(usize, usize)> {
        for (_, _, records) in batches {
            validate_record_ids(extractor_id, records)?;
        }
        let tx = self.conn.transaction()?;

        // 0. When committing a full extractor run, prune stale versions and deleted scopes inside
        //    the same transaction so collision checks never see dead rows and failures roll back cleanly.
        if let Some(active) = active_scopes {
            prune_missing_scopes_in_tx(&tx, extractor_id, extractor_version, active)?;
        }

        // 0b. Guard against exact `(extractor_id, scope_key)` collisions between manual
        //     (`siv ingest`) and automatic extractor scopes. Because `raw_entities` and
        //     `raw_relations` are keyed by `(extractor_id, scope_key)` without `extractor_version`,
        //     writing across the manual/automatic boundary would silently overwrite or later prune
        //     the other side's facts.
        {
            let check_sql = if extractor_version == "manual" {
                "SELECT EXISTS(
                     SELECT 1 FROM cache_entries
                     WHERE extractor_id = ?1 AND scope_key = ?2 AND extractor_version != 'manual'
                 )"
            } else {
                "SELECT EXISTS(
                     SELECT 1 FROM cache_entries
                     WHERE extractor_id = ?1 AND scope_key = ?2 AND extractor_version = 'manual'
                 )"
            };
            let mut chk_collision = tx.prepare_cached(check_sql)?;
            for (scope_key, _, _) in batches {
                let collides: i64 =
                    chk_collision.query_row(params![extractor_id, scope_key], |r| r.get(0))?;
                if collides != 0 {
                    return Err(StoreError::ManualScopeCollision {
                        extractor: extractor_id.to_string(),
                        scope: (*scope_key).to_string(),
                    });
                }
            }
        }

        // 1. Clear all dirty scopes up front so moved entities never collide with stale rows
        {
            let mut del_ent = tx.prepare_cached(
                "DELETE FROM main.raw_entities WHERE extractor_id = ?1 AND scope_key = ?2",
            )?;
            let mut del_rel = tx.prepare_cached(
                "DELETE FROM main.raw_relations WHERE extractor_id = ?1 AND scope_key = ?2",
            )?;
            // Partial API writes replace unversioned facts too. A prior version's
            // hash must never survive that replacement. Full runs already pruned it.
            let mut del_old = tx.prepare_cached(
                "DELETE FROM main.cache_entries WHERE extractor_id = ?1 AND scope_key = ?2
                 AND extractor_version != 'manual' AND extractor_version != ?3",
            )?;
            for (scope_key, _, _) in batches {
                if active_scopes.is_none() && extractor_version != "manual" {
                    del_old.execute(params![extractor_id, scope_key, extractor_version])?;
                }
                del_ent.execute(params![extractor_id, scope_key])?;
                del_rel.execute(params![extractor_id, scope_key])?;
            }
        }

        // 2. Insert all new entities/relations and update cache entries
        let mut entities_count = 0usize;
        let mut relations_count = 0usize;
        {
            let mut ins_ent = tx.prepare_cached(
                "INSERT OR REPLACE INTO main.raw_entities (extractor_id, scope_key, id, fact_type, attrs_json, source_file, line)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            let mut ins_rel = tx.prepare_cached(
                "INSERT INTO main.raw_relations (extractor_id, scope_key, name, from_id, to_json, source_file, line)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            let mut ins_cache = tx.prepare_cached(
                "INSERT OR REPLACE INTO main.cache_entries (extractor_id, extractor_version, scope_key, content_hash)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;

            for (scope_key, content_hash, records) in batches {
                let mut seen_in_scope: BTreeMap<&str, (&str, String, String)> = BTreeMap::new();
                for rec in *records {
                    match rec {
                        FactRecord::Header { .. } => {}
                        FactRecord::Entity {
                            id,
                            fact_type,
                            attrs,
                            source_file,
                            line,
                        } => {
                            let attrs_json =
                                serde_json::to_string(attrs).unwrap_or_else(|_| "{}".into());
                            let loc = format!("{source_file}:{line}");
                            if let Some((prev_ty, prev_attrs, prev_loc)) =
                                seen_in_scope.get(id.as_str())
                            {
                                if *prev_ty != fact_type.as_str() || prev_attrs != &attrs_json {
                                    return Err(StoreError::DuplicateEntityInScope {
                                        extractor: extractor_id.to_string(),
                                        id: id.as_str().into(),
                                        scope: (*scope_key).to_string(),
                                        first_loc: prev_loc.as_str().into(),
                                        second_loc: loc.into(),
                                        detail: payload_difference(
                                            (prev_ty, prev_attrs),
                                            (fact_type, &attrs_json),
                                        )
                                        .into(),
                                    });
                                }
                                continue;
                            }
                            seen_in_scope
                                .insert(id.as_str(), (fact_type.as_str(), attrs_json.clone(), loc));
                            ins_ent.execute(params![
                                extractor_id,
                                scope_key,
                                id,
                                fact_type,
                                attrs_json,
                                source_file,
                                *line as i64
                            ])?;
                            entities_count += 1;
                        }
                        FactRecord::Relation {
                            name,
                            from,
                            to,
                            source_file,
                            line,
                        } => {
                            let to_json = serde_json::to_string(to).unwrap_or_else(|_| "[]".into());
                            ins_rel.execute(params![
                                extractor_id,
                                scope_key,
                                name,
                                from,
                                to_json,
                                source_file,
                                *line as i64
                            ])?;
                            relations_count += 1;
                        }
                    }
                }
                ins_cache.execute(params![
                    extractor_id,
                    extractor_version,
                    scope_key,
                    content_hash
                ])?;
            }
        }

        // 3. Validate cross-scope payload consistency once over the consolidated extractor state (O(N))
        {
            let mut chk = tx.prepare_cached(
                "SELECT id
                 FROM raw_entities
                 WHERE extractor_id = ?1
                 GROUP BY id
                 HAVING COUNT(DISTINCT fact_type || char(0) || attrs_json) > 1
                 LIMIT 1",
            )?;
            let mut rows = chk.query(params![extractor_id])?;
            if let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                drop(rows);
                // Fetch the exact pair of scopes whose payloads actually differ (accurate even with 3+ scopes)
                let mut pair_stmt = tx.prepare_cached(
                    "SELECT scope_key, fact_type, attrs_json, source_file, line
                     FROM raw_entities
                     WHERE extractor_id = ?1 AND id = ?2
                     ORDER BY scope_key",
                )?;
                let mut pairs = pair_stmt.query_map(params![extractor_id, &id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        format!("{}:{}", row.get::<_, String>(3)?, row.get::<_, i64>(4)?),
                    ))
                })?;
                let (scope_a, ty_a, attrs_a, loc_a) =
                    pairs.next().ok_or(rusqlite::Error::QueryReturnedNoRows)??;
                for pair in pairs {
                    let (scope_b, ty_b, attrs_b, loc_b) = pair?;
                    if ty_a != ty_b || attrs_a != attrs_b {
                        let diff = payload_difference((&ty_a, &attrs_a), (&ty_b, &attrs_b));
                        return Err(StoreError::EntityIdCollision {
                            extractor: extractor_id.to_string(),
                            id,
                            scope_a,
                            scope_b,
                            detail: format!("{loc_a} vs {loc_b}, {diff}").into(),
                        });
                    }
                }
                return Err(StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows));
            }
        }

        for scope in temporal {
            temporal::save(&tx, extractor_id, extractor_version, scope)?;
        }
        tx.commit()?;
        Ok((entities_count, relations_count))
    }

    /// Removes retired automatic scopes and those carrying a different version,
    /// retaining active scopes that belong exclusively to the current version (ADR-012).
    pub fn prune_missing_scopes(
        &mut self,
        extractor_id: &str,
        extractor_version: &str,
        active_scopes: &[String],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        prune_missing_scopes_in_tx(&tx, extractor_id, extractor_version, active_scopes)?;
        tx.commit()?;
        Ok(())
    }

    /// Entity attributes and relation destinations occupy column 4 of the
    /// raw-row queries below. Look up scope ownership only on the error path.
    /// Do not echo JSON values: serde's data errors can include source text.
    fn decode_payload<T: serde::de::DeserializeOwned>(
        &self,
        row: &rusqlite::Row<'_>,
        field: &str,
    ) -> rusqlite::Result<(T, String)> {
        const INDEX: usize = 4;
        let fail = |reason: String| {
            let read = |i: usize| {
                row.get::<_, String>(i)
                    .unwrap_or_else(|_| "<unreadable>".into())
            };
            let extractor = read(0);
            let scope = read(1);
            let identity = if field == "attrs_json" {
                format!("entity '{}'", read(2))
            } else {
                format!("relation '{}' from '{}'", read(2), read(3))
            };
            let manual: rusqlite::Result<bool> = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM cache_entries
                 WHERE extractor_id=?1 AND scope_key=?2 AND extractor_version='manual')",
                params![extractor, scope],
                |r| r.get(0),
            );
            let recovery = match manual {
                Ok(true) => "restore the manual input with siv ingest for this producer and scope",
                Ok(false) => "rebuild automatic facts with siv run --invalidate-cache",
                Err(_) => "back up both Fact Stores before restoring the affected input",
            };
            rusqlite::Error::FromSqlConversionFailure(
                INDEX,
                row.get_ref(INDEX).map_or(rusqlite::types::Type::Text, |value| value.data_type()),
                format!("cannot decode {field} for producer '{extractor}', scope '{scope}', {identity}: {reason}. {recovery}").into(),
            )
        };
        let text: String = row
            .get(INDEX)
            .map_err(|_| fail("expected UTF-8 text".into()))?;
        let value = serde_json::from_str(&text).map_err(|error| {
            fail(format!(
                "invalid JSON ({:?}) at line {}, column {}",
                error.classify(),
                error.line(),
                error.column()
            ))
        })?;
        Ok((value, text))
    }

    pub fn load_all_entities(&self) -> Result<Vec<RawEntity>> {
        self.load_entities_checked(|_| Ok(()))
    }

    /// Check every physical row before identical entities across scopes coalesce.
    pub fn load_entities_checked(
        &self,
        mut check: impl FnMut(&RawEntity) -> Result<()>,
    ) -> Result<Vec<RawEntity>> {
        let mut stmt = self.conn.prepare(
            "SELECT extractor_id, scope_key, id, fact_type, attrs_json, source_file, line
             FROM raw_entities ORDER BY extractor_id, id, scope_key",
        )?;
        let rows = stmt.query_map([], |row| {
            let (attrs, attrs_str) = self.decode_payload(row, "attrs_json")?;
            Ok((
                RawEntity {
                    extractor_id: row.get(0)?,
                    scope_key: row.get(1)?,
                    id: row.get(2)?,
                    fact_type: row.get(3)?,
                    attrs,
                    source_file: row.get(5)?,
                    line: row.get::<_, i64>(6)?.max(0) as usize,
                },
                attrs_str,
            ))
        })?;
        // ORDER BY keeps each (extractor, id) together, with the first scope winning.
        // Compare the original payload against that first row even for a third or
        // later duplicate. No second copy of the entire entity inventory is needed.
        let mut out: Vec<RawEntity> = Vec::new();
        let mut previous_attrs = String::new();
        // Equal rows can coalesce across scopes of one producer. An ingest
        // contract and a same-named automatic producer have different bindings.
        // Consult ownership only for duplicate IDs, once per package.
        let mut manual_by_package: HashMap<String, HashSet<String>> = HashMap::new();
        for r in rows {
            let (ent, attrs_str) = r?;
            check(&ent)?;
            if let Some(prev) = out.last()
                && prev.extractor_id == ent.extractor_id
                && prev.id == ent.id
            {
                let scopes = if let Some(scopes) = manual_by_package.get(&ent.extractor_id) {
                    scopes
                } else {
                    let scopes = self
                        .manual_scope_keys(&ent.extractor_id)?
                        .into_iter()
                        .collect();
                    manual_by_package
                        .entry(ent.extractor_id.clone())
                        .or_insert(scopes)
                };
                let manual = scopes.contains(&ent.scope_key);
                let difference = if scopes.contains(&prev.scope_key) != manual {
                    let (manual, automatic) = if manual {
                        (&ent.scope_key, &prev.scope_key)
                    } else {
                        (&prev.scope_key, &ent.scope_key)
                    };
                    Some(format!(
                        "manual scope '{manual}' and automatic scope '{automatic}' have distinct producers; use a unique ID per producer"
                    ))
                } else if prev.fact_type != ent.fact_type || previous_attrs != attrs_str {
                    Some(payload_difference(
                        (&prev.fact_type, &previous_attrs),
                        (&ent.fact_type, &attrs_str),
                    ))
                } else {
                    None
                };
                if let Some(difference) = difference {
                    return Err(StoreError::EntityIdCollision {
                        extractor: ent.extractor_id,
                        id: ent.id,
                        scope_a: prev.scope_key.clone(),
                        scope_b: ent.scope_key,
                        detail: format!(
                            "{}:{} vs {}:{}, {difference}",
                            prev.source_file, prev.line, ent.source_file, ent.line
                        )
                        .into(),
                    });
                }
                continue;
            }
            previous_attrs = attrs_str;
            out.push(ent);
        }
        Ok(out)
    }

    pub fn load_all_relations(&self) -> Result<Vec<RawRelation>> {
        let mut stmt = self.conn.prepare(
            "SELECT extractor_id, scope_key, name, from_id, to_json, source_file, line
             FROM raw_relations ORDER BY name, from_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let (to_ids, _) = self.decode_payload(row, "to_json")?;
            Ok(RawRelation {
                extractor_id: row.get(0)?,
                scope_key: row.get(1)?,
                name: row.get(2)?,
                from_id: row.get(3)?,
                to_ids,
                source_file: row.get(5)?,
                line: row.get::<_, i64>(6)?.max(0) as usize,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

pub fn compute_file_hash(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex_encode(&hasher.finalize()))
}

pub fn compute_dir_hash(dir: &Path) -> Result<String> {
    compute_dir_hash_filtered(dir, &[])
}

/// The files that make up a `per_target`-scoped extractor scope: the regular files of
/// [`walk_scope_files`](crate::walk_scope_files)`(dir)` matching `patterns` (all regular files
/// when `patterns` is empty), sorted, as `(absolute path, path relative to `dir` with `/`
/// separators)`. Patterns are matched against the relative path (the file name when `dir` is
/// itself a file).
///
/// This is the single host-side definition of the scope's file set: [`hash_scope_files`] hashes
/// exactly this list and the extractor host (ADR-012 payload v1) hands exactly this list to the
/// extractor as `targets[].files`. Cache soundness relies on the extractor reading only
/// `targets[].files` (v1 CLI extractors are not filesystem-sandboxed).
///
/// Symlink containment is checked against `dir`; the extractor host calls
/// [`scope_files_filtered_in_project`] to check containment against `project_root`.
pub fn scope_files_filtered(dir: &Path, patterns: &[String]) -> Result<Vec<(PathBuf, String)>> {
    scope_files_filtered_in_project(dir, dir, patterns)
}

/// Like [`scope_files_filtered`], checking symlink containment against `project_root` instead
/// of `dir`. Directly targeted broken symlinks and broken symlinks below the target root that
/// match non-empty `patterns` fail closed; when `patterns` is empty, all regular files match
/// while stray broken symlinks below the target root are ignored (as are non-matching broken
/// symlinks when `patterns` is non-empty).
pub fn scope_files_filtered_in_project(
    dir: &Path,
    project_root: &Path,
    patterns: &[String],
) -> Result<Vec<(PathBuf, String)>> {
    scope_files_matching(dir, project_root, &FilePatterns::new(patterns)?)
}

pub(crate) fn scope_files_matching(
    dir: &Path,
    project_root: &Path,
    matcher: &FilePatterns,
) -> Result<Vec<(PathBuf, String)>> {
    let mut out = Vec::new();
    let (walk_dir, walked) = walk_scope_files_with_patterns(dir, project_root, matcher)?;
    let dir_is_file = walk_dir.is_file();
    for f in walked {
        let rel = if dir_is_file {
            f.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            f.strip_prefix(&walk_dir)
                .unwrap_or(&f)
                .to_string_lossy()
                .replace('\\', "/")
        };
        if matcher.is_match(&rel) {
            out.push((f, rel));
        }
    }
    Ok(out)
}

/// Deterministic SHA-256 over `(relative path, bytes)` of `files` (see [`scope_files_filtered`]).
pub fn hash_scope_files(files: &[(PathBuf, String)]) -> Result<String> {
    let mut hasher = Sha256::new();
    for (f, rel) in files {
        let bytes = fs::read(f).map_err(|source| StoreError::Io {
            path: f.clone(),
            source,
        })?;
        // Frame both fields: arbitrary file bytes may contain NULs and paths.
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn has_manual_scope_in_tx(
    tx: &rusqlite::Transaction<'_>,
    extractor_id: &str,
    scope_key: &str,
) -> Result<bool> {
    let exists: i64 = tx
        .prepare_cached(
            "SELECT EXISTS(
             SELECT 1 FROM cache_entries
             WHERE extractor_id = ?1 AND extractor_version = 'manual' AND scope_key = ?2
         )",
        )?
        .query_row(params![extractor_id, scope_key], |r| r.get(0))?;
    Ok(exists != 0)
}

fn clear_non_manual_extractor_in_tx(
    tx: &rusqlite::Transaction<'_>,
    extractor_id: &str,
) -> Result<()> {
    let scopes: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT scope_key FROM cache_entries \
             WHERE extractor_id = ?1 AND extractor_version != 'manual' \
             ORDER BY scope_key",
        )?;
        let rows = stmt.query_map(params![extractor_id], |row| row.get(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for s in &scopes {
        if has_manual_scope_in_tx(tx, extractor_id, s)? {
            return Err(StoreError::ManualScopeCollision {
                extractor: extractor_id.to_string(),
                scope: s.clone(),
            });
        }
    }
    for s in scopes {
        tx.prepare_cached(
            "DELETE FROM main.cache_entries WHERE extractor_id = ?1 AND extractor_version != 'manual' AND scope_key = ?2",
        )?
        .execute(params![extractor_id, s])?;
        tx.prepare_cached(
            "DELETE FROM main.raw_entities WHERE extractor_id = ?1 AND scope_key = ?2",
        )?
        .execute(params![extractor_id, s])?;
        tx.prepare_cached(
            "DELETE FROM main.raw_relations WHERE extractor_id = ?1 AND scope_key = ?2",
        )?
        .execute(params![extractor_id, s])?;
    }
    Ok(())
}

/// One row per automatic scope. The flag is true when *any* entry is stale:
/// two versions of one key share raw rows, so neither can be trusted as a hit.
fn automatic_scope_versions(
    conn: &Connection,
    extractor_id: &str,
    version: &str,
) -> Result<Vec<(String, bool)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT scope_key, MAX(extractor_version != ?2) FROM cache_entries
         WHERE extractor_id = ?1 AND extractor_version != 'manual'
         GROUP BY scope_key ORDER BY scope_key",
    )?;
    let rows = stmt.query_map(params![extractor_id, version], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Deletes non-manual cached scopes for `extractor_id` whose version changed or whose
/// `scope_key` is no longer in `active_scopes`, inside the caller's SQLite transaction.
/// Fails closed with [`StoreError::ManualScopeCollision`] if any scope being pruned also has a
/// `manual` (`siv ingest`) entry on the exact same `(extractor_id, scope_key)`.
fn prune_missing_scopes_in_tx(
    tx: &rusqlite::Transaction<'_>,
    extractor_id: &str,
    extractor_version: &str,
    active_scopes: &[String],
) -> Result<()> {
    if extractor_version == "manual" {
        return Err(StoreError::ReservedExtractorVersion {
            extractor: extractor_id.into(),
        });
    }
    let active: HashSet<&str> = active_scopes.iter().map(String::as_str).collect();
    let to_prune: Vec<String> = automatic_scope_versions(tx, extractor_id, extractor_version)?
        .into_iter()
        .filter_map(|(scope, stale)| (stale || !active.contains(scope.as_str())).then_some(scope))
        .collect();
    for s in &to_prune {
        if has_manual_scope_in_tx(tx, extractor_id, s)? {
            return Err(StoreError::ManualScopeCollision {
                extractor: extractor_id.to_string(),
                scope: s.clone(),
            });
        }
    }
    for s in to_prune {
        tx.prepare_cached(
            "DELETE FROM main.cache_entries WHERE extractor_id = ?1 AND extractor_version != 'manual' AND scope_key = ?2",
        )?
        .execute(params![extractor_id, s])?;
        tx.prepare_cached(
            "DELETE FROM main.raw_entities WHERE extractor_id = ?1 AND scope_key = ?2",
        )?
        .execute(params![extractor_id, s])?;
        tx.prepare_cached(
            "DELETE FROM main.raw_relations WHERE extractor_id = ?1 AND scope_key = ?2",
        )?
        .execute(params![extractor_id, s])?;
    }
    Ok(())
}

/// Computes a deterministic SHA-256 hash over regular files in `dir` matching `patterns`
/// (excluding unmatched files such as READMEs when `patterns` is non-empty, or hashing all
/// regular files when `patterns` is empty; ADR-012).
///
/// This is the single-directory helper over [`scope_files_filtered`] (sorted, `.gitignore` not
/// honoured, `.siv` skipped at `depth > 0` to preserve `v1` historical selection and single-scope
/// grouping, symlinks contained within `dir`, directly targeted broken symlinks and broken
/// symlinks matching non-empty `patterns` fail closed while stray non-matching/empty-pattern
/// broken symlinks below `dir` are ignored). The extractor host hashes
/// [`scope_files_filtered_in_project`] against `project_root`; cache soundness assumes the
/// extractor reads only `targets[].files`. Patterns are matched against paths relative to `dir`.
pub fn compute_dir_hash_filtered(dir: &Path, patterns: &[String]) -> Result<String> {
    hash_scope_files(&scope_files_filtered(dir, patterns)?)
}

pub(crate) fn validate_record_ids(extractor_id: &str, records: &[FactRecord]) -> Result<()> {
    let validate_id = |id: &str| {
        if id.trim().is_empty() || id == "__system__" || id.chars().any(char::is_control) {
            Err(StoreError::InvalidId {
                extractor: extractor_id.to_owned(),
                id: id.to_owned(),
            })
        } else {
            Ok(())
        }
    };
    for record in records {
        match record {
            FactRecord::Entity { id, .. } => validate_id(id)?,
            FactRecord::Relation { from, to, .. } => {
                validate_id(from)?;
                for endpoint in to {
                    validate_id(endpoint)?;
                }
            }
            FactRecord::Header { .. } => {}
        }
    }
    Ok(())
}
