//! Visibility, search and traversal shared by both SQLite entry points.
use petgraph::Direction::{Incoming, Outgoing};
use rusqlite::Connection;
use std::collections::HashMap;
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
// Bind the requested ID directly: SQLite may evaluate a join-derived suffix
// against the pair index before its cursor is positioned.
pub(crate) const PAIR_TARGET: &str =
    " AND substr(CAST(r.target_id AS BLOB),-12)=substr(CAST(? AS BLOB),-12)";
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

// NetworkX shortest_path expands the smaller frontier, breaking ties forward.
pub(crate) fn bfs_path(
    start: i64,
    goal: i64,
    mut expand: impl FnMut(i64, petgraph::Direction, &mut Vec<i64>) -> rusqlite::Result<()>,
) -> rusqlite::Result<Option<Vec<i64>>> {
    if start == goal {
        return Ok(Some(vec![start]));
    }
    let mut neighbors = Vec::new();
    let mut forward = vec![start];
    let mut reverse = vec![goal];
    let mut pred = HashMap::from([(start, start)]);
    let mut succ = HashMap::from([(goal, goal)]);
    let mut next = Vec::new();
    let meeting = 'search: loop {
        if forward.is_empty() || reverse.is_empty() {
            return Ok(None);
        }
        let (frontier, seen, other, direction) = if forward.len() <= reverse.len() {
            (&mut forward, &mut pred, &succ, Outgoing)
        } else {
            (&mut reverse, &mut succ, &pred, Incoming)
        };
        for node in frontier.drain(..) {
            expand(node, direction, &mut neighbors)?;
            for neighbor in neighbors.drain(..) {
                if let std::collections::hash_map::Entry::Vacant(entry) = seen.entry(neighbor) {
                    entry.insert(node);
                    next.push(neighbor);
                }
                if other.contains_key(&neighbor) {
                    break 'search neighbor;
                }
            }
        }
        std::mem::swap(frontier, &mut next);
    };
    let mut path = vec![meeting];
    let mut node = meeting;
    while node != start {
        node = pred[&node];
        path.push(node);
    }
    path.reverse();
    node = meeting;
    while node != goal {
        node = succ[&node];
        path.push(node);
    }
    Ok(Some(path))
}
