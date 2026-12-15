//! Database operations module.
//!
//! Trusted file-level operations, not an authorization or lifecycle API.
//! Batches do not refresh an open Python graph's in-memory projection.

use crate::types::{BatchResult, MnemosyneError, QueryResult};
use pyo3::prelude::*;
use rusqlite::{
    params, params_from_iter, Connection, OpenFlags, OptionalExtension, Transaction,
    TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ============================================================================
// Database Types
// ============================================================================

#[pyclass]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EntityInsert {
    #[pyo3(get, set)]
    pub id: String,
    #[pyo3(get, set)]
    pub entity_type: String,
    #[pyo3(get, set)]
    pub name: String,
    #[pyo3(get, set)]
    pub properties: String, // JSON
    #[pyo3(get, set)]
    pub created_at: String,
    #[pyo3(get, set)]
    pub updated_at: String,
    #[pyo3(get, set)]
    pub version: i32,
    #[pyo3(get, set)]
    pub scope_id: Option<String>,
    #[pyo3(get, set)]
    pub source_channel: String,
    #[pyo3(get, set)]
    pub content_hash: Option<String>,
}

#[pymethods]
impl EntityInsert {
    #[new]
    #[pyo3(signature = (id, entity_type, name, properties, created_at, updated_at, version=1, scope_id=None, source_channel="legacy".to_string(), content_hash=None))]
    fn new(
        id: String,
        entity_type: String,
        name: String,
        properties: String,
        created_at: String,
        updated_at: String,
        version: i32,
        scope_id: Option<String>,
        source_channel: String,
        content_hash: Option<String>,
    ) -> Self {
        Self {
            id,
            entity_type,
            name,
            properties,
            created_at,
            updated_at,
            version,
            scope_id,
            source_channel,
            content_hash,
        }
    }
}

#[pyclass]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelationInsert {
    #[pyo3(get, set)]
    pub id: String,
    #[pyo3(get, set)]
    pub source_id: String,
    #[pyo3(get, set)]
    pub target_id: String,
    #[pyo3(get, set)]
    pub relation_type: String,
    #[pyo3(get, set)]
    pub properties: String, // JSON
    #[pyo3(get, set)]
    pub created_at: String,
    #[pyo3(get, set)]
    pub version: i32,
    #[pyo3(get, set)]
    pub scope_id: Option<String>,
    #[pyo3(get, set)]
    pub source_channel: String,
}

#[pymethods]
impl RelationInsert {
    #[new]
    #[pyo3(signature = (id, source_id, target_id, relation_type, properties, created_at, version=1, scope_id=None, source_channel="legacy".to_string()))]
    fn new(
        id: String,
        source_id: String,
        target_id: String,
        relation_type: String,
        properties: String,
        created_at: String,
        version: i32,
        scope_id: Option<String>,
        source_channel: String,
    ) -> Self {
        Self {
            id,
            source_id,
            target_id,
            relation_type,
            properties,
            created_at,
            version,
            scope_id,
            source_channel,
        }
    }
}

#[pyclass]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EntityUpdate {
    #[pyo3(get, set)]
    pub id: String,
    #[pyo3(get, set)]
    pub entity_type: String,
    #[pyo3(get, set)]
    pub name: String,
    #[pyo3(get, set)]
    pub properties: String, // JSON
    #[pyo3(get, set)]
    pub updated_at: String,
    #[pyo3(get, set)]
    pub scope_id: Option<String>,
    #[pyo3(get, set)]
    pub source_channel: String,
    #[pyo3(get, set)]
    pub content_hash: Option<String>,
}

#[pymethods]
impl EntityUpdate {
    #[new]
    #[pyo3(signature = (id, entity_type, name, properties, updated_at, scope_id=None, source_channel="legacy".to_string(), content_hash=None))]
    fn new(
        id: String,
        entity_type: String,
        name: String,
        properties: String,
        updated_at: String,
        scope_id: Option<String>,
        source_channel: String,
        content_hash: Option<String>,
    ) -> Self {
        Self {
            id,
            entity_type,
            name,
            properties,
            updated_at,
            scope_id,
            source_channel,
            content_hash,
        }
    }
}

// ============================================================================
// Database Operations
// ============================================================================

/// Execute trusted raw SQL, including writes, without scope or channel filtering.
/// Never use this as a graph query or expose it to untrusted callers.
///
/// Args:
///     db_path: Path to SQLite database
///     sql: SQL query to execute (can contain ? placeholders)
///     params: Optional list of parameters for placeholders
///
/// Returns:
///     QueryResult with rows as JSON array and row count
#[pyfunction]
pub fn execute_query(
    db_path: String,
    sql: String,
    params: Option<Vec<String>>,
) -> PyResult<QueryResult> {
    #[cfg(feature = "host-sqlite")]
    crate::lifecycle::ensure_sqlite()?;
    let conn = Connection::open(db_path)
        .map_err(|e| MnemosyneError::Db(e))?;

    let mut rows = Vec::new();

    if let Some(param_list) = params {
        let param_refs: Vec<&dyn rusqlite::ToSql> = param_list.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
        let mut stmt = conn.prepare(&sql)
            .map_err(|e| MnemosyneError::Db(e))?;

        let column_count = stmt.column_count();
        let column_names: Vec<String> = (0..column_count)
            .map(|i| match stmt.column_name(i) {
                Ok(name) => name.to_string(),
                Err(_) => format!("col_{}", i),
            })
            .collect();

        let query_rows = stmt.query_map(params_from_iter(param_refs.iter()), |row| {
            let mut row_map = HashMap::new();
            for i in 0..column_count {
                let name = column_names[i].clone();

                // Try to get value as different types
                let value: serde_json::Value = if let Ok(Some(v)) = row.get::<_, Option<String>>(i) {
                    v.into()
                } else if let Ok(Some(v)) = row.get::<_, Option<i64>>(i) {
                    v.into()
                } else if let Ok(Some(v)) = row.get::<_, Option<f64>>(i) {
                    v.into()
                } else if let Ok(Some(v)) = row.get::<_, Option<bool>>(i) {
                    v.into()
                } else {
                    serde_json::Value::Null
                };

                row_map.insert(name, value);
            }
            Ok(row_map)
        })
        .map_err(|e| MnemosyneError::Db(e))?;

        for row_result in query_rows {
            rows.push(row_result.map_err(|e| MnemosyneError::Db(e))?);
        }
    } else {
        let mut stmt = conn.prepare(&sql)
            .map_err(|e| MnemosyneError::Db(e))?;

        let column_count = stmt.column_count();
        let column_names: Vec<String> = (0..column_count)
            .map(|i| match stmt.column_name(i) {
                Ok(name) => name.to_string(),
                Err(_) => format!("col_{}", i),
            })
            .collect();

        let query_rows = stmt.query_map([], |row| {
            let mut row_map = HashMap::new();
            for i in 0..column_count {
                let name = column_names[i].clone();

                let value: serde_json::Value = if let Ok(Some(v)) = row.get::<_, Option<String>>(i) {
                    v.into()
                } else if let Ok(Some(v)) = row.get::<_, Option<i64>>(i) {
                    v.into()
                } else if let Ok(Some(v)) = row.get::<_, Option<f64>>(i) {
                    v.into()
                } else if let Ok(Some(v)) = row.get::<_, Option<bool>>(i) {
                    v.into()
                } else {
                    serde_json::Value::Null
                };

                row_map.insert(name, value);
            }
            Ok(row_map)
        })
        .map_err(|e| MnemosyneError::Db(e))?;

        for row_result in query_rows {
            rows.push(row_result.map_err(|e| MnemosyneError::Db(e))?);
        }
    }

    let rows_json = serde_json::to_string(&rows)
        .map_err(|e| MnemosyneError::Json(e))?;

    Ok(QueryResult {
        rows: rows_json,
        row_count: rows.len(),
    })
}

/// Insert or advance entities by one version. Exact replays are skipped.
/// A rejected row fails the entire batch; SQLite failures raise RuntimeError.
#[pyfunction]
pub fn batch_insert_entities(
    db_path: String,
    entities: Vec<EntityInsert>,
) -> PyResult<BatchResult> {
    Ok(write_batch(db_path, entities, |batch, entity| {
        let row = EntityUpdate {
            id: entity.id,
            entity_type: entity.entity_type,
            name: entity.name,
            properties: entity.properties,
            updated_at: entity.updated_at,
            scope_id: entity.scope_id,
            source_channel: entity.source_channel,
            content_hash: entity.content_hash,
        };
        batch.entity(row, Some((entity.created_at, entity.version)), false)
    })?)
}

/// Insert or advance relation metadata without changing endpoints or direction.
/// A rejected row fails the entire batch; SQLite failures raise RuntimeError.
#[pyfunction]
pub fn batch_insert_relations(
    db_path: String,
    relations: Vec<RelationInsert>,
) -> PyResult<BatchResult> {
    Ok(write_batch(db_path, relations, |batch, row| batch.relation(row))?)
}

/// Update entities, optionally skipping matching non-null content hashes.
/// A rejected row fails the entire batch; SQLite failures raise RuntimeError.
#[pyfunction]
pub fn batch_update_entities(
    db_path: String,
    entities: Vec<EntityUpdate>,
    skip_unchanged: bool,
) -> PyResult<BatchResult> {
    Ok(write_batch(db_path, entities, |batch, row| {
        batch.entity(row, None, skip_unchanged)
    })?)
}

enum Outcome {
    Inserted,
    Updated,
    Skipped,
    Rejected,
}

struct Batch<'a> {
    tx: Transaction<'a>,
    history: bool,
    lifecycle: bool,
    scope_channels: bool,
}

// A legacy write must invalidate pending approvals. A lifecycle write must
// never open a second gate or mutate a partially initialized store.
const INTACT_LIFECYCLE: &str = include_str!("lifecycle/intact.sql");

fn write_batch<T>(
    db_path: String,
    rows: Vec<T>,
    write: impl Fn(&Batch<'_>, T) -> rusqlite::Result<Outcome>,
) -> Result<BatchResult, MnemosyneError> {
    #[cfg(feature = "host-sqlite")]
    crate::lifecycle::ensure_sqlite()?;
    let mut conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Standalone batch callers may have only the two legacy tables. Never
    // create or migrate a schema, or silently omit history on a lifecycle DB.
    let (history, lifecycle, scope_channels) = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_history' COLLATE NOCASE),
                EXISTS(SELECT 1 FROM sqlite_master WHERE lower(name) GLOB 'lifecycle_*'),
                EXISTS(SELECT 1 FROM pragma_table_info('scopes') WHERE name='source_channel' COLLATE NOCASE)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if lifecycle {
        tx.query_row(INTACT_LIFECYCLE, [], |_| Ok(()))?;
    }
    let batch = Batch { tx, history, lifecycle, scope_channels };
    let size = rows.len();
    let mut result = BatchResult { inserted: 0, updated: 0, failed: 0 };
    for row in rows {
        match write(&batch, row)? {
            Outcome::Inserted => result.inserted += 1,
            Outcome::Updated => result.updated += 1,
            Outcome::Skipped => {}
            Outcome::Rejected => {
                batch.tx.rollback()?;
                return Ok(BatchResult { inserted: 0, updated: 0, failed: size });
            }
        }
    }
    batch.tx.commit()?;
    Ok(result)
}

impl Batch<'_> {
    fn allowed(
        &self,
        kind: &str,
        id: &str,
        scope: Option<&str>,
        channel: &str,
        properties: &str,
    ) -> rusqlite::Result<bool> {
        if channel == "work-slack" || properties.contains('\0') {
            return Ok(false);
        }
        // json_each compares decoded top-level keys, including escaped names
        // and keys whose value is JSON null. Never interpret nested metadata.
        let live: bool = self.tx.prepare_cached(
            "SELECT CASE WHEN json_valid(?1) THEN json_type(?1)='object'
                AND NOT EXISTS(SELECT 1 FROM json_each(?1) WHERE key='tombstoned_at')
             ELSE 0 END",
        )?.query_row([properties], |r| r.get(0))?;
        if !live {
            return Ok(false);
        }
        if self.scope_channels && scope.is_some() {
            let isolated: bool = self.tx.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM scopes WHERE id=? AND source_channel='work-slack')",
            )?.query_row([scope], |r| r.get(0))?;
            if isolated {
                return Ok(false);
            }
        }
        // Check before even a hash skip. Excluded IDs remain managed after
        // their current row disappears; never open the lifecycle writing gate.
        if !self.lifecycle {
            return Ok(true);
        }
        self.tx.prepare_cached(
            "SELECT NOT EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind=? AND target_id=?)",
        )?.query_row([kind, id], |row| row.get(0))
    }

    fn entity(
        &self,
        row: EntityUpdate,
        insert: Option<(String, i32)>,
        skip_unchanged: bool,
    ) -> rusqlite::Result<Outcome> {
        if !self.allowed("entity", &row.id, row.scope_id.as_deref(), &row.source_channel, &row.properties)? {
            return Ok(Outcome::Rejected);
        }
        let existing = self.tx.prepare_cached(
            "SELECT version,
                    scope_id IS ?2 AND source_channel IS NOT 'work-slack'
                        AND (?7='legacy' OR source_channel IS 'legacy' OR source_channel IS ?7)
                        AND NOT EXISTS(SELECT 1 FROM json_each(properties) WHERE key='tombstoned_at'),
                    content_hash IS ?3,
                    type=?4 AND name=?5 AND properties IS ?6
                        AND (?7='legacy' OR source_channel IS ?7)
             FROM entities WHERE id=?1",
        )?.query_row(
            params![row.id, row.scope_id, row.content_hash, row.entity_type, row.name,
                    row.properties, row.source_channel],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?, r.get::<_, bool>(3)?)),
        ).optional()?;

        let (outcome, action, changed) = if let Some((version, allowed, same_hash, same)) = existing {
            if !allowed {
                return Ok(Outcome::Rejected);
            }
            if let Some((_, incoming)) = insert {
                let incoming = i64::from(incoming);
                if incoming == version && same && (row.content_hash.is_none() || same_hash) {
                    return Ok(Outcome::Skipped);
                }
                if incoming - 1 != version {
                    return Ok(Outcome::Rejected);
                }
            } else if skip_unchanged && row.content_hash.is_some() && same_hash {
                return Ok(Outcome::Skipped);
            }
            let changes = self.tx.prepare_cached(
                "UPDATE entities SET type=?, name=?, properties=?, updated_at=?, version=version+1,
                    source_channel=COALESCE(NULLIF(?, 'legacy'), source_channel),
                    content_hash=COALESCE(?, content_hash) WHERE id=?",
            )?.execute(params![row.entity_type, row.name, row.properties, row.updated_at,
                               row.source_channel, row.content_hash, row.id])?;
            (Outcome::Updated, "updated", changes)
        } else {
            let Some((created_at, version)) = insert else {
                return Ok(Outcome::Rejected);
            };
            let changes = self.tx.prepare_cached(
                "INSERT INTO entities (id,type,name,properties,created_at,updated_at,version,
                    scope_id,source_channel,content_hash) VALUES (?,?,?,?,?,?,?,?,?,?)",
            )?.execute(params![row.id, row.entity_type, row.name, row.properties, created_at,
                               row.updated_at, version, row.scope_id, row.source_channel, row.content_hash])?;
            (Outcome::Inserted, "created", changes)
        };
        if changed != 1 {
            return Ok(Outcome::Rejected);
        }
        if self.history {
            let recorded = self.tx.prepare_cached(
                "INSERT INTO entity_history (entity_id,type,name,properties,changed_at,change_type,version)
                 SELECT id,type,name,properties,updated_at,?,version FROM entities WHERE id=?",
            )?.execute(params![action, row.id])?;
            if recorded != 1 {
                return Ok(Outcome::Rejected);
            }
        }
        Ok(outcome)
    }

    fn relation(&self, row: RelationInsert) -> rusqlite::Result<Outcome> {
        if !self.allowed("relation", &row.id, row.scope_id.as_deref(), &row.source_channel, &row.properties)? {
            return Ok(Outcome::Rejected);
        }
        let mut endpoint = self.tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM entities WHERE id=? AND scope_id IS ?
                AND source_channel IS NOT 'work-slack'
                AND NOT EXISTS(SELECT 1 FROM json_each(properties) WHERE key='tombstoned_at'))",
        )?;
        for id in [&row.source_id, &row.target_id] {
            if !endpoint.query_row(params![id, row.scope_id], |r| r.get::<_, bool>(0))? {
                return Ok(Outcome::Rejected);
            }
        }
        let existing = self.tx.prepare_cached(
            "SELECT version,
                    scope_id IS ?2 AND source_channel IS NOT 'work-slack'
                        AND (?7='legacy' OR source_channel IS 'legacy' OR source_channel IS ?7)
                        AND NOT EXISTS(SELECT 1 FROM json_each(properties) WHERE key='tombstoned_at')
                        AND source_id=?3 AND target_id=?4 AND relation_type=?5,
                    properties IS ?6 AND (?7='legacy' OR source_channel IS ?7)
             FROM relations WHERE id=?1",
        )?.query_row(
            params![row.id, row.scope_id, row.source_id, row.target_id, row.relation_type,
                    row.properties, row.source_channel],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?)),
        ).optional()?;

        let (outcome, changed) = if let Some((version, allowed, same)) = existing {
            if !allowed {
                return Ok(Outcome::Rejected);
            }
            if i64::from(row.version) == version && same {
                return Ok(Outcome::Skipped);
            }
            if i64::from(row.version) - 1 != version {
                return Ok(Outcome::Rejected);
            }
            let changes = self.tx.prepare_cached(
                "UPDATE relations SET properties=?, version=version+1,
                    source_channel=COALESCE(NULLIF(?, 'legacy'), source_channel) WHERE id=?",
            )?.execute(params![row.properties, row.source_channel, row.id])?;
            (Outcome::Updated, changes)
        } else {
            let changes = self.tx.prepare_cached(
                "INSERT INTO relations (id,source_id,target_id,relation_type,properties,created_at,
                    version,scope_id,source_channel) VALUES (?,?,?,?,?,?,?,?,?)",
            )?.execute(params![row.id, row.source_id, row.target_id, row.relation_type,
                               row.properties, row.created_at, row.version, row.scope_id, row.source_channel])?;
            (Outcome::Inserted, changes)
        };
        Ok(if changed == 1 { outcome } else { Outcome::Rejected })
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn create_test_db() -> NamedTempFile {
        let file = NamedTempFile::new().unwrap();
        let conn = Connection::open(file.path()).unwrap();

        // Create schema
        conn.execute(
            "CREATE TABLE entities (
                id TEXT PRIMARY KEY,
                type TEXT NOT NULL,
                name TEXT NOT NULL,
                properties TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                version INTEGER DEFAULT 1,
                scope_id TEXT,
                source_channel TEXT DEFAULT 'legacy',
                content_hash TEXT
            )",
            [],
        ).unwrap();

        conn.execute(
            "CREATE TABLE relations (
                id TEXT PRIMARY KEY,
                source_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                relation_type TEXT NOT NULL,
                properties TEXT,
                created_at TEXT NOT NULL,
                version INTEGER DEFAULT 1,
                scope_id TEXT,
                source_channel TEXT DEFAULT 'legacy'
            )",
            [],
        ).unwrap();

        file
    }

    #[test]
    fn test_execute_query_basic() {
        let db = create_test_db();
        let conn = Connection::open(db.path()).unwrap();

        // Insert test data
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            ["e1", "function", "testFunc", "{}", "2024-01-01", "2024-01-01"],
        ).unwrap();

        // Test query
        let result = execute_query(
            db.path().to_str().unwrap().to_string(),
            "SELECT * FROM entities".to_string(),
            None,
        ).unwrap();

        assert_eq!(result.row_count, 1);
    }

    #[test]
    fn test_batch_insert_entities() {
        let db = create_test_db();

        let entities = vec![
            EntityInsert::new(
                "e1".to_string(),
                "function".to_string(),
                "testFunc1".to_string(),
                "{}".to_string(),
                "2024-01-01T00:00:00Z".to_string(),
                "2024-01-01T00:00:00Z".to_string(),
                1,
                None,
                "rust".to_string(),
                None,
            ),
            EntityInsert::new(
                "e2".to_string(),
                "class".to_string(),
                "TestClass".to_string(),
                "{}".to_string(),
                "2024-01-01T00:00:00Z".to_string(),
                "2024-01-01T00:00:00Z".to_string(),
                1,
                None,
                "rust".to_string(),
                None,
            ),
        ];

        let result = batch_insert_entities(db.path().to_str().unwrap().to_string(), entities).unwrap();

        assert_eq!(result.inserted, 2);
        assert_eq!(result.updated, 0);
        assert_eq!(result.failed, 0);
    }

    #[test]
    fn test_batch_insert_relations() {
        let db = create_test_db();

        // First insert entities
        let conn = Connection::open(db.path()).unwrap();
        conn.execute(
            "INSERT INTO entities (id, type, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
            ["e1", "entity", "Entity1", "2024-01-01", "2024-01-01"],
        ).unwrap();
        conn.execute(
            "INSERT INTO entities (id, type, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
            ["e2", "entity", "Entity2", "2024-01-01", "2024-01-01"],
        ).unwrap();
        drop(conn);

        // Insert relations
        let relations = vec![
            RelationInsert::new(
                "r1".to_string(),
                "e1".to_string(),
                "e2".to_string(),
                "connected_to".to_string(),
                "{}".to_string(),
                "2024-01-01T00:00:00Z".to_string(),
                1,
                None,
                "rust".to_string(),
            ),
        ];

        let result = batch_insert_relations(db.path().to_str().unwrap().to_string(), relations).unwrap();

        assert_eq!(result.inserted, 1);
        assert_eq!(result.updated, 0);
        assert_eq!(result.failed, 0);
    }

    #[test]
    fn test_batch_update_entities() {
        let db = create_test_db();

        // First insert an entity
        let conn = Connection::open(db.path()).unwrap();
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at, content_hash) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ["e1", "function", "testFunc", "{}", "2024-01-01", "2024-01-01", "hash1"],
        ).unwrap();
        drop(conn);

        // Update with skip_unchanged = true (should skip)
        let updates = vec![
            EntityUpdate::new(
                "e1".to_string(),
                "function".to_string(),
                "testFunc".to_string(),
                "{}".to_string(),
                "2024-01-02T00:00:00Z".to_string(),
                None,
                "rust".to_string(),
                Some("hash1".to_string()),
            ),
        ];

        let result = batch_update_entities(db.path().to_str().unwrap().to_string(), updates, true).unwrap();

        assert_eq!(result.updated, 0); // Should be skipped
        assert_eq!(result.failed, 0);

        // Update with different hash (should update)
        let updates = vec![
            EntityUpdate::new(
                "e1".to_string(),
                "function".to_string(),
                "testFunc".to_string(),
                "{}".to_string(),
                "2024-01-02T00:00:00Z".to_string(),
                None,
                "rust".to_string(),
                Some("hash2".to_string()),
            ),
        ];

        let result = batch_update_entities(db.path().to_str().unwrap().to_string(), updates, true).unwrap();

        assert_eq!(result.updated, 1);
        assert_eq!(result.failed, 0);
    }
}
