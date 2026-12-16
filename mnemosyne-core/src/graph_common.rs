//! Visibility, search and traversal shared by both SQLite entry points.
use rusqlite::{params_from_iter, Connection, OptionalExtension, Result as SqlResult};
use std::collections::{HashMap, HashSet, VecDeque};
use unicode_normalization::UnicodeNormalization;

/// Match Python Path.resolve() for database, project and document fingerprints.
#[cfg(any(feature = "cli", feature = "host-sqlite"))]
pub(crate) fn resolved_name(
    path: &std::path::Path,
) -> Result<std::borrow::Cow<'_, str>, &'static str> {
    let path = path.to_str().ok_or("path is not UTF-8")?;
    #[cfg(windows)]
    {
        if let Some(tail) = path.strip_prefix(r"\\?\UNC\") {
            return Ok(format!(r"\\{tail}").into());
        }
        return Ok(path.trim_start_matches(r"\\?\").into());
    }
    #[cfg(not(windows))]
    Ok(path.into())
}

// Trusted local queries, not caller authorization. `scope_id` is an exact filter.
// Lifecycle publishes current rows here; legacy tombstones remain queryable.
// IS NOT keeps legacy NULL channels, unlike !=.
pub(crate) const VISIBLE_ENTITY: &str = "e.source_channel IS NOT 'work-slack'";
// Let FTS supply rowids in BM25 order before fetching and filtering entities.
// Pin the rank function per query, even if the table has a custom default.
pub(crate) const RANKED_ENTITIES: &str =
    "entity_fts(?, 'bm25()') CROSS JOIN entities e ON e.rowid=entity_fts.rowid";
// Bind the requested ID directly: SQLite may evaluate a join-derived suffix
// against the pair index before its cursor is positioned.
pub(crate) const PAIR_TARGET: &str =
    " AND substr(CAST(r.target_id AS BLOB),-6)=substr(CAST(? AS BLOB),-6)";
pub(crate) const VISIBLE_RELATIONS: &str = "
    FROM relations r
    JOIN entities s ON s.id = r.source_id
    JOIN entities t ON t.id = r.target_id
    WHERE r.source_channel IS NOT 'work-slack'
      AND s.source_channel IS NOT 'work-slack'
      AND t.source_channel IS NOT 'work-slack'";
pub(crate) fn fts_search_ready(conn: &Connection) -> rusqlite::Result<bool> {
    let enabled: bool = conn.query_row(
        "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
        [],
        |row| row.get(0),
    )?;
    Ok(enabled && table_exists(conn, "entity_fts")?)
}

pub(crate) fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [name],
        |row| row.get(0),
    )
}

// Like graph/fts.py, treat ordinary punctuation as text, not MATCH operators.
pub(crate) fn search_values(term: &str, ranked: bool) -> Vec<String> {
    if ranked {
        let upper = term.to_uppercase();
        if term.contains('"')
            || term.starts_with('(')
            || upper.contains(" AND ")
            || upper.contains(" OR ")
        {
            return vec![term.into()];
        }
    }
    let normalized: String;
    let term = if term.is_ascii() {
        term
    } else {
        normalized = term.nfkc().collect();
        normalized.trim()
    };
    if term.is_empty() {
        return Vec::new();
    }
    let separator = |ch: char| ch.is_whitespace() || matches!(ch, '-' | '_' | '/');
    let compact = term.replace(separator, "");
    let mut variants = Vec::new();
    if !ranked {
        variants.push(term);
    }
    for part in term.split(separator).chain([compact.as_str()]) {
        if !part.is_empty() && !variants.contains(&part) {
            variants.push(part);
        }
    }
    if ranked {
        let tokens: Vec<_> = variants.iter().map(|part| format!("\"{part}\"*")).collect();
        vec![tokens.join(" OR ")]
    } else {
        variants.iter().map(|part| format!("%{part}%")).collect()
    }
}

/// Resolve an exact visible ID first, otherwise all visible names in stable order.
pub(crate) fn path_nodes(
    conn: &Connection,
    token: &str,
    (filter, params): (&str, &[&str]),
) -> SqlResult<Vec<i64>> {
    let bindings = || params_from_iter(std::iter::once(token).chain(params.iter().copied()));
    let mut by_id = conn.prepare_cached(&format!(
        "SELECT e.rowid FROM entities e WHERE e.id=? AND {filter}"
    ))?;
    if let Some(id) = by_id.query_row(bindings(), |row| row.get(0)).optional()? {
        return Ok(vec![id]);
    }
    let mut names = conn.prepare_cached(&format!(
        "SELECT e.rowid FROM entities e WHERE e.name=? AND {filter} ORDER BY e.id"
    ))?;
    let rows = names.query_map(bindings(), |row| row.get(0))?;
    rows.collect()
}

/// The caller holds the snapshot. Expand only the indexed outgoing edges of
/// reached nodes; keep the first visible edge to each neighbor in relation ID order.
pub(crate) fn bfs_path(
    conn: &Connection,
    starts: Vec<i64>,
    targets: Vec<i64>,
    (nodes, node_params): (&str, &[&str]),
    (edges, edge_params): (&str, &[&str]),
) -> SqlResult<(Vec<String>, Vec<String>)> {
    let mut ids = conn.prepare_cached("SELECT id FROM entities WHERE rowid=?")?;
    let targets: HashSet<_> = targets.into_iter().collect();
    for start in &starts {
        if targets.contains(start) {
            return Ok((vec![ids.query_row([start], |row| row.get(0))?], Vec::new()));
        }
    }

    let mut neighbors = conn.prepare_cached(&format!(
        "SELECT e.rowid, r.rowid FROM relations r JOIN entities e ON e.id=r.target_id
         WHERE r.source_id=(SELECT id FROM entities WHERE rowid=?) AND {edges} AND {nodes}
         ORDER BY r.id"
    ))?;
    for (i, value) in edge_params.iter().chain(node_params).enumerate() {
        neighbors.raw_bind_parameter(i + 2, value)?;
    }
    let mut parent: HashMap<_, _> = starts.iter().map(|&id| (id, (id, 0))).collect();
    let mut queue = VecDeque::from(starts);
    let mut found = 'search: loop {
        let Some(node) = queue.pop_front() else {
            return Ok((Vec::new(), Vec::new()));
        };
        neighbors.raw_bind_parameter(1, node)?;
        let mut rows = neighbors.raw_query();
        while let Some(row) = rows.next()? {
            let next = row.get::<_, i64>(0)?;
            if let std::collections::hash_map::Entry::Vacant(entry) = parent.entry(next) {
                entry.insert((node, row.get::<_, i64>(1)?));
                if targets.contains(&next) {
                    break 'search next;
                }
                queue.push_back(next);
            }
        }
    };

    let mut labels = conn.prepare_cached("SELECT relation_type FROM relations WHERE rowid=?")?;
    let mut path = Vec::new();
    let mut kinds = Vec::new();
    loop {
        path.push(ids.query_row([found], |row| row.get(0))?);
        let (prev, edge) = parent[&found];
        if prev == found {
            break;
        }
        kinds.push(labels.query_row([edge], |row| row.get(0))?);
        found = prev;
    }
    path.reverse();
    kinds.reverse();
    Ok((path, kinds))
}
