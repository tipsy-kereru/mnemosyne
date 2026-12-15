//! SQL shared by the host SQLite callback and the standalone read-only CLI.
use crate::graph_common::{bfs_path, fts_search_ready, VISIBLE_ENTITY, VISIBLE_RELATIONS};
use petgraph::{unionfind::UnionFind, Direction};
use rusqlite::{params_from_iter, Connection, OptionalExtension, Result as SqlResult};
use std::collections::{HashMap, HashSet};

// Keep nullable legacy channels and full SQLite versions. Python decodes the
// original properties JSON with the same numeric and error semantics as before.
type Entity = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
);
type Relation = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
);
type Hit = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);
#[cfg(feature = "host-sqlite")]
type History = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<i64>,
);
type Scope = (String, Option<String>, String, String, usize);

pub(crate) enum Output {
    Entities(Vec<Entity>),
    Relations(Vec<Relation>),
    Hits(Vec<Hit>),
    #[cfg(feature = "host-sqlite")]
    History(Vec<History>),
    Scopes(Vec<Scope>),
    Path(Vec<String>, Vec<String>),
    Stats(usize, usize, Vec<(String, usize)>, usize, usize),
    Missing,
}

pub(crate) fn read(
    conn: &Connection,
    operation: &str,
    args: &[String],
    filters: &Filters,
) -> SqlResult<Output> {
    // Keep name resolution and every BFS frontier on a single snapshot.
    // A caller's own transaction must never be committed or rolled back.
    let _snapshot = if matches!(operation, "path" | "stats") && conn.is_autocommit() {
        Some(conn.unchecked_transaction()?)
    } else {
        None
    };
    match (operation, args) {
        ("path", [start, end]) => path(conn, filters, start, end),
        ("stats", []) => stats(conn),
        #[cfg(feature = "host-sqlite")]
        ("history", [id]) => {
            let mut stmt = conn.prepare_cached(
                "SELECT entity_id,type,name,properties,changed_at,change_type,version
                         FROM entity_history WHERE entity_id=? ORDER BY version DESC",
            )?;
            let rows = stmt.query_map([id], |row| row.try_into())?;
            Ok(Output::History(rows.collect::<SqlResult<_>>()?))
        }
        ("scope", [id]) => {
            let mut stmt = conn.prepare_cached(
                        "WITH RECURSIVE tree(id) AS (
                            SELECT id FROM scopes WHERE id=? AND source_channel IS NOT 'work-slack'
                            UNION SELECT s.id FROM scopes s JOIN tree ON s.parent_id=tree.id
                            WHERE s.source_channel IS NOT 'work-slack')
                         SELECT s.id,s.parent_id,s.name,s.scope_type,
                            (SELECT count(*) FROM entities e WHERE e.scope_id=s.id AND e.source_channel IS NOT 'work-slack')
                         FROM tree JOIN scopes s ON tree.id=s.id ORDER BY s.rowid")?;
            let rows = stmt.query_map([id], |row| row.try_into())?;
            Ok(Output::Scopes(rows.collect::<SqlResult<_>>()?))
        }
        ("relation_id", [id]) => relations(conn, filters, Some(id), &[]),
        ("relation", [_] | [_, _, _]) => relations(conn, filters, None, args),
        _ => entities(conn, filters, operation, args),
    }
}

#[derive(Default)]
pub(crate) struct Filters {
    pub scopes: Option<Vec<Option<String>>>,
    pub channel: Option<String>,
    pub after: Option<String>,
    pub before: Option<String>,
}

impl Filters {
    // A relation query filters its endpoints by scope only. Path queries apply
    // channel and time to both nodes and edges, just like the visible topology.
    fn append<'a>(
        &'a self,
        sql: &mut String,
        params: &mut Vec<&'a str>,
        alias: &str,
        scope_only: bool,
    ) {
        if let Some(ids) = &self.scopes {
            if ids.is_empty() {
                sql.push_str(" AND 0");
                return;
            }
            sql.push_str(" AND (");
            let start = params.len();
            params.extend(ids.iter().filter_map(Option::as_deref));
            if params.len() > start {
                sql.push_str(alias);
                sql.push_str(".scope_id IN (?");
                for _ in start + 1..params.len() {
                    sql.push_str(",?");
                }
                sql.push(')');
            }
            if ids.contains(&None) {
                if params.len() > start {
                    sql.push_str(" OR ");
                }
                sql.push_str(alias);
                sql.push_str(".scope_id IS NULL");
            }
            sql.push(')');
        }
        if !scope_only {
            for (suffix, value) in [
                (".source_channel=?", &self.channel),
                (".created_at>?", &self.after),
                (".created_at<?", &self.before),
            ] {
                if let Some(value) = value {
                    sql.push_str(" AND ");
                    sql.push_str(alias);
                    sql.push_str(suffix);
                    params.push(value);
                }
            }
        }
    }
}

fn entities(conn: &Connection, filters: &Filters, op: &str, args: &[String]) -> SqlResult<Output> {
    let search = matches!(op, "fts" | "like");
    let mut sql = String::from(if search {
        "SELECT e.id,e.type,e.name,e.properties,e.scope_id,e.source_channel FROM "
    } else {
        "SELECT e.id,e.type,e.name,e.properties,e.created_at,e.updated_at,e.version,e.scope_id,e.source_channel FROM "
    });
    if op == "fts" {
        if !fts_search_ready(conn)? {
            return Ok(Output::Missing);
        }
        sql.push_str("entity_fts JOIN entities e ON e.rowid=entity_fts.rowid WHERE ");
    } else {
        sql.push_str("entities e WHERE ");
    }
    sql.push_str(VISIBLE_ENTITY);
    let mut params: Vec<&str> = Vec::new();
    match (op, args) {
        ("entity_id", [id]) => {
            sql.push_str(" AND e.id=?");
            params.push(id);
        }
        ("entity", [kind]) | ("active", [kind]) => {
            sql.push_str(" AND e.type=?");
            params.push(kind);
        }
        ("entity", [kind, name]) | ("wildcard", [kind, name]) => {
            sql.push_str(if op == "wildcard" {
                " AND e.type=? AND e.name LIKE ?"
            } else {
                " AND e.type=? AND e.name=?"
            });
            params.extend([kind.as_str(), name.as_str()]);
        }
        ("active", []) => (),
        ("fts", [term]) => {
            sql.push_str(" AND entity_fts MATCH ?");
            params.push(term);
        }
        ("like", patterns) => {
            sql.push_str(" AND (");
            for (i, pattern) in patterns.iter().enumerate() {
                if i != 0 {
                    sql.push_str(" OR ");
                }
                sql.push_str("e.name LIKE ? OR e.properties LIKE ?");
                params.extend([pattern.as_str(), pattern.as_str()]);
            }
            sql.push(')');
        }
        _ => return Err(rusqlite::Error::InvalidQuery),
    }
    if op == "active" {
        sql.push_str(" AND (e.properties IS NULL OR e.properties NOT LIKE '%tombstoned_at%')");
    }
    filters.append(&mut sql, &mut params, "e", false);
    if op == "fts" {
        sql.push_str(" ORDER BY bm25(entity_fts) LIMIT 100");
    }
    let mut stmt = conn.prepare_cached(&sql)?;
    if search {
        let rows = stmt.query_map(params_from_iter(params), |row| row.try_into())?;
        Ok(Output::Hits(rows.collect::<SqlResult<_>>()?))
    } else {
        let rows = stmt.query_map(params_from_iter(params), |row| row.try_into())?;
        Ok(Output::Entities(rows.collect::<SqlResult<_>>()?))
    }
}

fn relations(
    conn: &Connection,
    filters: &Filters,
    id: Option<&String>,
    args: &[String],
) -> SqlResult<Output> {
    let mut sql = format!("SELECT r.id,r.source_id,r.target_id,r.relation_type,r.properties,r.created_at,r.version,r.scope_id,r.source_channel {VISIBLE_RELATIONS}");
    let mut params: Vec<&str> = Vec::new();
    filters.append(&mut sql, &mut params, "r", false);
    for endpoint in ["s", "t"] {
        filters.append(&mut sql, &mut params, endpoint, true);
    }
    if let Some(id) = id {
        sql.push_str(" AND r.id=?");
        params.push(id);
    } else {
        sql.push_str(" AND r.relation_type=?");
        params.extend(args.iter().map(String::as_str));
        if args.len() == 3 {
            sql.push_str(" AND r.source_id=? AND r.target_id=?");
            sql.push_str(crate::graph_common::PAIR_TARGET);
            params.push(&args[2]);
        }
        sql.push_str(" ORDER BY r.rowid");
    }
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| row.try_into())?;
    Ok(Output::Relations(rows.collect::<SqlResult<_>>()?))
}

fn path(conn: &Connection, filters: &Filters, start: &str, end: &str) -> SqlResult<Output> {
    let mut sql = format!("SELECT e.rowid FROM entities e WHERE e.name=? AND {VISIBLE_ENTITY}");
    let mut node_params = Vec::new();
    filters.append(&mut sql, &mut node_params, "e", false);
    sql.push_str(" ORDER BY e.rowid LIMIT 1");
    let mut names = conn.prepare_cached(&sql)?;
    let mut lookup = |name: &str| {
        names
            .query_row(
                params_from_iter(std::iter::once(name).chain(node_params.iter().copied())),
                |row| row.get::<_, i64>(0),
            )
            .optional()
    };
    let (Some(start), Some(end)) = (lookup(start)?, lookup(end)?) else {
        return Ok(Output::Missing);
    };
    let mut edge_filter = String::from("r.source_channel IS NOT 'work-slack'");
    let mut params = Vec::new();
    filters.append(&mut edge_filter, &mut params, "r", false);
    let edge_params = params.len();
    let mut next_filter = String::from(VISIBLE_ENTITY);
    filters.append(&mut next_filter, &mut params, "e", false);
    // The current endpoint was already checked. Check the next one before
    // offering it to BFS, including on the reverse frontier.
    let neighbors = |here: &str, next: &str| {
        conn.prepare_cached(&format!(
        "SELECT e.rowid FROM relations r JOIN entities e ON e.id=r.{next}
         WHERE r.{here}=(SELECT id FROM entities WHERE rowid=?) AND {edge_filter} AND {next_filter} ORDER BY r.rowid"))
    };
    let mut forward = neighbors("source_id", "target_id")?;
    let mut reverse = neighbors("target_id", "source_id")?;
    for stmt in [&mut forward, &mut reverse] {
        for (i, value) in params.iter().enumerate() {
            stmt.raw_bind_parameter(i + 2, value)?;
        }
    }
    let Some(nodes) = bfs_path(start, end, |node, direction, out| {
        let stmt = if direction == Direction::Outgoing {
            &mut forward
        } else {
            &mut reverse
        };
        stmt.raw_bind_parameter(1, node)?;
        let mut rows = stmt.raw_query();
        while let Some(row) = rows.next()? {
            out.push(row.get(0)?);
        }
        Ok(())
    })?
    else {
        return Ok(Output::Path(Vec::new(), Vec::new()));
    };
    let mut ids = conn.prepare_cached("SELECT id FROM entities WHERE rowid=?")?;
    let path = nodes
        .into_iter()
        .map(|n| ids.query_row([n], |row| row.get::<_, String>(0)))
        .collect::<SqlResult<Vec<_>>>()?;
    // Parallel edges retain their first neighbor position but the last visible label.
    let mut labels = conn.prepare_cached(&format!(
        "SELECT relation_type FROM relations r
        WHERE r.source_id=?1 AND r.target_id=?2
          AND substr(CAST(r.target_id AS BLOB),-12)=substr(CAST(?2 AS BLOB),-12)
          AND {edge_filter} ORDER BY r.rowid DESC LIMIT 1"
    ))?;
    let kinds = path
        .windows(2)
        .map(|pair| {
            labels.query_row(
                params_from_iter(
                    pair.iter()
                        .map(String::as_str)
                        .chain(params[..edge_params].iter().copied()),
                ),
                |row| row.get(0),
            )
        })
        .collect::<SqlResult<_>>()?;
    Ok(Output::Path(path, kinds))
}

fn stats(conn: &Connection) -> SqlResult<Output> {
    let mut nodes = HashMap::new();
    let mut types = HashMap::<String, usize>::new();
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT id,type FROM entities WHERE source_channel IS NOT 'work-slack' ORDER BY rowid",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        nodes.insert(row.get::<_, String>(0)?, nodes.len());
        let kind: String = row.get(1)?;
        let pos = *types.entry(kind).or_insert_with_key(|name| {
            counts.push((name.clone(), 0));
            counts.len() - 1
        });
        counts[pos].1 += 1;
    }
    let mut sets = UnionFind::new(nodes.len());
    let mut components = nodes.len();
    let mut edges = 0;
    let mut pairs = HashSet::new();
    let mut stmt = conn.prepare_cached(
        "SELECT source_id,target_id FROM relations WHERE source_channel IS NOT 'work-slack'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (Some(&a), Some(&b)) = (
            nodes.get(&row.get::<_, String>(0)?),
            nodes.get(&row.get::<_, String>(1)?),
        ) else {
            continue;
        };
        edges += 1;
        if pairs.insert((a, b)) && sets.union(a, b) {
            components -= 1;
        }
    }
    Ok(Output::Stats(
        nodes.len(),
        edges,
        counts,
        pairs.len(),
        components,
    ))
}
