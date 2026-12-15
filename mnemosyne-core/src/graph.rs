//! Graph operations module.
//!
//! Provides high-performance graph query operations using SQLite and petgraph.

use crate::graph_common::{bfs_path, fts_search_ready, search_values, table_exists, VISIBLE_ENTITY, VISIBLE_RELATIONS};
use crate::types::{EntityQuery, GraphStats, MnemosyneError, RelationQuery};
use petgraph::graphmap::DiGraphMap;
use pyo3::prelude::*;
use rusqlite::{params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::HashMap;

// ============================================================================
// Graph Query Result Types
// ============================================================================

#[pyclass]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EntityResult {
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
}

#[pymethods]
impl EntityResult {
    #[new]
    #[pyo3(signature = (id, entity_type, name, properties, created_at, updated_at, version, scope_id=None, source_channel="legacy".to_string()))]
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
        }
    }

    fn __repr__(&self) -> String {
        format!("EntityResult(id={}, type={}, name={})", self.id, self.entity_type, self.name)
    }
}

#[pyclass]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelationResult {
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
impl RelationResult {
    #[new]
    #[pyo3(signature = (id, source_id, target_id, relation_type, properties, created_at, version, scope_id=None, source_channel="legacy".to_string()))]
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

    fn __repr__(&self) -> String {
        format!(
            "RelationResult(id={}, type={}, {} -> {})",
            self.id, self.relation_type, self.source_id, self.target_id
        )
    }
}

#[pyclass]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathResult {
    #[pyo3(get, set)]
    pub path: Vec<String>,     // Entity IDs in order
    #[pyo3(get, set)]
    pub relations: Vec<String>, // Relation types between each step
    #[pyo3(get, set)]
    pub length: usize,
}

#[pymethods]
impl PathResult {
    #[new]
    fn new(path: Vec<String>, relations: Vec<String>) -> Self {
        let length = if path.is_empty() { 0 } else { path.len() - 1 };
        Self { path, relations, length }
    }

    fn __repr__(&self) -> String {
        format!("PathResult(length={}, path={:?})", self.length, self.path)
    }
}

// ============================================================================
// Graph read boundary
// ============================================================================

const ENTITY_SCOPE: &str = " AND e.scope_id = ?";
const RELATION_SCOPE: &str = " AND r.scope_id = ?1 AND s.scope_id = ?1 AND t.scope_id = ?1";

fn open_graph(path: String) -> Result<Connection, MnemosyneError> {
    #[cfg(feature = "host-sqlite")]
    crate::lifecycle::ensure_sqlite()?;
    Ok(Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

fn properties(row: &rusqlite::Row<'_>) -> rusqlite::Result<String> {
    Ok(row.get::<_, Option<String>>("properties")?
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "{}".into()))
}

// ============================================================================
// Graph Query Functions
// ============================================================================

/// Query entities with full-text search and filtering.
///
/// Args:
///     db_path: Path to SQLite database
///     query: EntityQuery with search term, type filter, scope filter, and limit
///
/// Returns:
///     List of EntityResult objects matching the query
#[pyfunction]
pub fn query_entities(db_path: String, query: &EntityQuery) -> PyResult<Vec<EntityResult>> {
    let conn = open_graph(db_path)?;
    let Some(raw) = query.search_term.as_deref().map(str::trim) else {
        return Ok(entity_rows(&conn, query, &[], false).map_err(MnemosyneError::Db)?);
    };
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if fts_search_ready(&conn).map_err(MnemosyneError::Db)? {
        let search = search_values(raw, true);
        match entity_rows(&conn, query, &search, true) {
            // KnowledgeGraph retries malformed MATCH expressions with LIKE.
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.extended_code == rusqlite::ffi::SQLITE_ERROR => {}
            result => return Ok(result.map_err(MnemosyneError::Db)?),
        }
    }
    let search = search_values(raw, false);
    Ok(entity_rows(&conn, query, &search, false).map_err(MnemosyneError::Db)?)
}

fn entity_rows(
    conn: &Connection,
    query: &EntityQuery,
    search: &[String],
    ranked: bool,
) -> rusqlite::Result<Vec<EntityResult>> {
    if query.search_term.is_some() && search.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = if ranked {
        format!("SELECT e.* FROM entity_fts JOIN entities e ON e.rowid = entity_fts.rowid
                 WHERE {VISIBLE_ENTITY} AND entity_fts MATCH ?")
    } else {
        format!("SELECT e.* FROM entities e WHERE {VISIBLE_ENTITY}")
    };
    let mut params = Vec::new();
    if ranked {
        params.push(search[0].as_str());
    } else if !search.is_empty() {
        sql.push_str(" AND (");
        for value in search {
            if !params.is_empty() {
                sql.push_str(" OR ");
            }
            sql.push_str("e.name LIKE ? OR e.properties LIKE ?");
            params.extend([value.as_str(), value.as_str()]);
        }
        sql.push(')');
    }
    if let Some(entity_type) = &query.entity_type {
        sql.push_str(" AND e.type = ?");
        params.push(entity_type);
    }
    if let Some(scope_id) = &query.scope_id {
        sql.push_str(ENTITY_SCOPE);
        params.push(scope_id);
    }
    sql.push_str(if ranked {
        " ORDER BY bm25(entity_fts), e.rowid"
    } else {
        " ORDER BY e.rowid"
    });
    sql.push_str(&format!(" LIMIT {}", query.limit));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        Ok(EntityResult {
            id: row.get("id")?,
            entity_type: row.get("type")?,
            name: row.get("name")?,
            properties: properties(row)?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            version: row.get("version")?,
            scope_id: row.get("scope_id")?,
            source_channel: row.get::<_, Option<String>>("source_channel")?.unwrap_or_else(|| "legacy".into()),
        })
    })?;
    rows.collect()
}

/// Query relations with filtering.
///
/// Args:
///     db_path: Path to SQLite database
///     query: RelationQuery with source, relation, target, scope filters, and limit
///
/// Returns:
///     List of RelationResult objects matching the query
#[pyfunction]
pub fn query_relations(db_path: String, query: &RelationQuery) -> PyResult<Vec<RelationResult>> {
    let conn = open_graph(db_path)?;
    let mut sql = format!("SELECT r.* {VISIBLE_RELATIONS}");
    let mut params = Vec::new();
    if let Some(scope_id) = &query.scope_id {
        sql.push_str(RELATION_SCOPE);
        params.push(scope_id);
    }
    for (column, value) in [
        ("source_id", &query.source),
        ("relation_type", &query.relation),
        ("target_id", &query.target),
    ] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND r.{column} = ?"));
            params.push(value);
        }
    }
    if let (Some(_), Some(target)) = (&query.source, &query.target) {
        sql.push_str(crate::graph_common::PAIR_TARGET);
        params.push(target);
    }
    sql.push_str(&format!(" ORDER BY r.rowid LIMIT {}", query.limit));

    let mut stmt = conn.prepare(&sql).map_err(MnemosyneError::Db)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        Ok(RelationResult {
            id: row.get("id")?,
            source_id: row.get("source_id")?,
            target_id: row.get("target_id")?,
            relation_type: row.get("relation_type")?,
            properties: properties(row)?,
            created_at: row.get("created_at")?,
            version: row.get("version")?,
            scope_id: row.get("scope_id")?,
            source_channel: row.get::<_, Option<String>>("source_channel")?.unwrap_or_else(|| "legacy".into()),
        })
    }).map_err(MnemosyneError::Db)?;
    Ok(rows.collect::<rusqlite::Result<_>>().map_err(MnemosyneError::Db)?)
}

/// Find shortest path between two entities.
///
/// Args:
///     db_path: Path to SQLite database
///     source_name: Name of the source entity
///     target_name: Name of the target entity
///     scope_id: Optional exact filter on every entity and relation in the path
///
/// Returns:
///     PathResult with the shortest path and relations, or None if no path exists
#[pyfunction]
#[pyo3(signature = (db_path, source_name, target_name, scope_id=None))]
pub fn find_path(
    db_path: String,
    source_name: String,
    target_name: String,
    scope_id: Option<&str>,
) -> PyResult<Option<PathResult>> {
    let mut conn = open_graph(db_path)?;
    // Resolve names, traverse edges and read IDs from the same projection.
    let tx = conn.transaction().map_err(MnemosyneError::Db)?;
    let scope = scope_id.map_or("", |_| ENTITY_SCOPE);
    let lookup_sql = format!(
        "SELECT e.rowid FROM entities e WHERE e.name = ? AND {VISIBLE_ENTITY}{scope}
         ORDER BY e.rowid LIMIT 1"
    );
    let lookup = |name: &str, role: &str| -> Result<i64, MnemosyneError> {
        tx.query_row(
            &lookup_sql,
            params_from_iter(std::iter::once(name).chain(scope_id)),
            |row| row.get(0),
        ).optional()?.ok_or_else(|| {
            MnemosyneError::InvalidInput(format!("{role} entity not found: {name}"))
        })
    };
    let source = lookup(&source_name, "Source")?;
    let target = lookup(&target_name, "Target")?;
    Ok(shortest_path(&tx, source, target, scope_id).map_err(MnemosyneError::Db)?)
}

/// Get graph statistics.
///
/// Args:
///     db_path: Path to SQLite database
///     scope_id: Optional exact filter on entities, relations and scopes
///
/// Returns:
///     GraphStats with entity count, relation count, scope count, and type distribution
#[pyfunction]
#[pyo3(signature = (db_path, scope_id=None))]
pub fn get_stats(db_path: String, scope_id: Option<&str>) -> PyResult<GraphStats> {
    let mut conn = open_graph(db_path)?;
    let tx = conn.transaction().map_err(MnemosyneError::Db)?;
    let entity_scope = scope_id.map_or("", |_| ENTITY_SCOPE);
    let relation_scope = scope_id.map_or("", |_| RELATION_SCOPE);
    let mut stmt = tx.prepare(&format!(
        "SELECT e.type, COUNT(*) FROM entities e WHERE {VISIBLE_ENTITY}{entity_scope} GROUP BY e.type"
    )).map_err(MnemosyneError::Db)?;
    let type_counts = stmt.query_map(params_from_iter(scope_id), |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(MnemosyneError::Db)?
        .collect::<rusqlite::Result<BTreeMap<String, usize>>>()
        .map_err(MnemosyneError::Db)?;
    let relation_count = tx.query_row(
        &format!("SELECT COUNT(*) {VISIBLE_RELATIONS}{relation_scope}"),
        params_from_iter(scope_id), |row| row.get(0),
    ).map_err(MnemosyneError::Db)?;
    let scope_count = if table_exists(&tx, "scopes").map_err(MnemosyneError::Db)? {
        let has_channel: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('scopes') WHERE name = 'source_channel')",
            [], |row| row.get(0),
        ).map_err(MnemosyneError::Db)?;
        let visible = if has_channel { "source_channel IS NOT 'work-slack'" } else { "1" };
        let scope = scope_id.map_or("", |_| " AND id = ?");
        tx.query_row(
            &format!("SELECT COUNT(*) FROM scopes WHERE {visible}{scope}"),
            params_from_iter(scope_id), |row| row.get(0),
        ).map_err(MnemosyneError::Db)?
    } else {
        0
    };
    Ok(GraphStats {
        entity_count: type_counts.values().sum(),
        relation_count,
        scope_count,
        type_counts: serde_json::to_string(&type_counts).map_err(MnemosyneError::Json)?,
    })
}

fn shortest_path(
    conn: &Connection,
    source: i64,
    target: i64,
    scope_id: Option<&str>,
) -> rusqlite::Result<Option<PathResult>> {
    // Like NetworkX DiGraph, retain first neighbor order and the last edge label.
    let mut graph = DiGraphMap::new();
    if source != target {
        let scope = scope_id.map_or("", |_| RELATION_SCOPE);
        let mut stmt = conn.prepare(&format!(
            "SELECT s.rowid, t.rowid, r.relation_type {VISIBLE_RELATIONS}{scope} ORDER BY r.rowid"
        ))?;
        let mut rows = stmt.query(params_from_iter(scope_id))?;
        while let Some(row) = rows.next()? {
            graph.add_edge(row.get(0)?, row.get(1)?, row.get::<_, String>(2)?);
        }
    }
    let Some(nodes) = bfs_path(source, target, |node, direction, neighbors| {
        neighbors.extend(graph.neighbors_directed(node, direction));
        Ok(())
    })? else {
        return Ok(None);
    };
    let mut stmt = conn.prepare("SELECT id FROM entities WHERE rowid = ?")?;
    let ids = nodes.iter().map(|node| stmt.query_row([node], |row| row.get(0)))
        .collect::<rusqlite::Result<_>>()?;
    let labels = nodes.windows(2)
        .map(|pair| graph[(pair[0], pair[1])].clone())
        .collect();
    Ok(Some(PathResult::new(ids, labels)))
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
                source_channel TEXT DEFAULT 'legacy'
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

        // Insert test entities
        let entities = vec![
            ("e1", "function", "authenticateUser", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", Some("s1")),
            ("e2", "class", "AuthService", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", Some("s1")),
            ("e3", "function", "validateToken", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", Some("s1")),
            ("e4", "function", "fetchUserData", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", Some("s2")),
        ];

        for e in entities {
            conn.execute(
                "INSERT INTO entities (id, type, name, properties, created_at, updated_at, scope_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
                rusqlite::params![e.0, e.1, e.2, e.3, e.4, e.5, e.6],
            ).unwrap();
        }

        // Insert test relations
        conn.execute(
            "INSERT INTO relations (id, source_id, target_id, relation_type, properties, created_at, scope_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["r1", "e2", "e1", "contains", "{}", "2024-01-01T00:00:00Z", Some("s1")],
        ).unwrap();

        conn.execute(
            "INSERT INTO relations (id, source_id, target_id, relation_type, properties, created_at, scope_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["r2", "e1", "e3", "calls", "{}", "2024-01-01T00:00:00Z", Some("s1")],
        ).unwrap();

        file
    }

    #[test]
    fn test_query_entities_basic() {
        let db = create_test_db();
        let query = EntityQuery {
            search_term: None,
            entity_type: Some("function".to_string()),
            scope_id: None,
            limit: 100,
        };

        let results = query_entities(db.path().to_str().unwrap().to_string(), &query).unwrap();
        assert_eq!(results.len(), 3); // 3 functions in scope s1
    }

    #[test]
    fn test_query_relations() {
        let db = create_test_db();
        let query = RelationQuery {
            source: Some("e2".to_string()),
            relation: None,
            target: None,
            scope_id: None,
            limit: 100,
        };

        let results = query_relations(db.path().to_str().unwrap().to_string(), &query).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].source_id, "e2");
        assert_eq!(results[0].target_id, "e1");
    }

    #[test]
    fn test_get_stats() {
        let db = create_test_db();
        let stats = get_stats(db.path().to_str().unwrap().to_string(), None).unwrap();
        assert_eq!(stats.entity_count, 4);
        assert_eq!(stats.relation_count, 2);

        let type_counts: HashMap<String, usize> = serde_json::from_str(&stats.type_counts).unwrap();
        assert_eq!(type_counts.get("function"), Some(&3));
        assert_eq!(type_counts.get("class"), Some(&1));
    }

    #[test]
    fn test_find_path() {
        let db = create_test_db();
        let result = find_path(
            db.path().to_str().unwrap().to_string(),
            "AuthService".to_string(),
            "validateToken".to_string(),
            None,
        ).unwrap();

        assert!(result.is_some());
        let path = result.unwrap();
        assert_eq!(path.length, 2);
        assert_eq!(path.path, vec!["e2", "e1", "e3"]);
        assert_eq!(path.relations, vec!["contains", "calls"]);
    }
}
