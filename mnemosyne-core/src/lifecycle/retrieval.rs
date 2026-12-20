//! Offline ask/chat retrieval. Question text is data, never graph DSL.
use super::*;
use crate::graph_common::{
    bfs_path, fts_search_ready, path_nodes, table_exists, RANKED_ENTITIES, VISIBLE_ENTITY,
    VISIBLE_RELATIONS,
};
use crate::{graph_read::Filters, query, Result};
use rusqlite::params_from_iter;
mod router;
use router::{route, Plan};

const ENTITY: &str = "SELECT e.id,e.type,e.name,e.properties,e.scope_id,e.source_channel FROM";
const EDGE: &str =
    "SELECT r.id,r.source_id,r.target_id,r.relation_type,r.properties,r.scope_id,r.source_channel";
const MAX_PATH: usize = 20;

// Apply the same visibility checks during traversal as during materialization;
// otherwise a hidden shortcut can mask a longer visible path.
fn restrict<'a>(filters: &'a Filters, sql: &mut String, params: &mut Vec<&'a str>, alias: &str) {
    filters.append(sql, params, alias, false);
    sql.push_str(&format!(" AND NOT EXISTS(SELECT 1 FROM json_each(NULLIF({alias}.properties,'')) WHERE key='tombstoned_at')
        AND NOT EXISTS(SELECT 1 FROM scopes sc WHERE sc.id={alias}.scope_id AND sc.source_channel='work-slack')"));
}

fn fts(terms: &[&str]) -> String {
    terms
        .iter()
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn lookup(db: &Db, filters: &Filters, plan: &Plan) -> Result<Vec<Value>> {
    let mut sql = format!("{ENTITY} entities e WHERE {VISIBLE_ENTITY}");
    let mut params = Vec::new();
    restrict(filters, &mut sql, &mut params, "e");
    if !plan.entities.is_empty() {
        let names = encode(&plan.entities)?;
        let rows = db.all(&format!("{sql} AND (e.id IN (SELECT value FROM json_each(?)) OR e.name COLLATE NOCASE IN (SELECT value FROM json_each(?))) ORDER BY e.rowid LIMIT 10"),
            params_from_iter(params.iter().copied().chain([names.as_str(),&names])))?;
        if !rows.is_empty() {
            return Ok(rows);
        }
    }
    if fts_search_ready(db.conn)? {
        let mut ranked = format!("{ENTITY} {RANKED_ENTITIES} WHERE {VISIBLE_ENTITY}");
        let term = fts(&plan.terms);
        let mut bindings = vec![term.as_str()];
        restrict(filters, &mut ranked, &mut bindings, "e");
        ranked.push_str(" ORDER BY entity_fts.rank LIMIT 10");
        let rows = db.all(&ranked, params_from_iter(bindings))?;
        if !rows.is_empty() {
            return Ok(rows);
        }
    }
    let terms = encode(&plan.terms)?;
    params.push(&terms);
    sql.push_str(" AND EXISTS(SELECT 1 FROM json_each(?) q WHERE instr(lower(e.name),lower(q.value)) OR instr(lower(e.properties),lower(q.value))) ORDER BY e.rowid LIMIT 10");
    Ok(db.all(&sql, params_from_iter(params))?)
}

fn relations(db: &Db, filters: &Filters, plan: &Plan) -> Result<Vec<Value>> {
    let kinds = encode(&plan.relations)?;
    let mut sql = format!(
        "{EDGE} {VISIBLE_RELATIONS} AND r.relation_type IN (SELECT value FROM json_each(?))"
    );
    let mut params = vec![kinds.as_str()];
    for alias in ["r", "s", "t"] {
        restrict(filters, &mut sql, &mut params, alias);
    }
    let endpoint = |a: &str| format!("({a}.id=? OR {a}.name=? COLLATE NOCASE)");
    let first = plan.entities[0];
    sql.push_str(" AND ");
    if let Some(&second) = plan.entities.get(1) {
        sql.push_str(&format!("{} AND {}", endpoint("s"), endpoint("t")));
        params.extend([first, first, second, second]);
    } else if let Some(incoming) = plan.incoming {
        sql.push_str(&endpoint(if incoming { "t" } else { "s" }));
        params.extend([first, first]);
    } else {
        sql.push_str(&format!("({} OR {})", endpoint("s"), endpoint("t")));
        params.extend([first; 4]);
    }
    sql.push_str(" ORDER BY r.rowid LIMIT 10");
    Ok(db.all(&sql, params_from_iter(params))?)
}

fn path(db: &Db, filters: &Filters, names: &[&str]) -> Result<(Vec<String>, Vec<Value>)> {
    let mut nodes = VISIBLE_ENTITY.to_owned();
    let mut np = Vec::new();
    restrict(filters, &mut nodes, &mut np, "e");
    let nodes = (nodes.as_str(), np.as_slice());
    let starts = path_nodes(db.conn, names[0], nodes)?;
    let targets = path_nodes(db.conn, names[1], nodes)?;
    if starts.is_empty() || targets.is_empty() {
        return Ok(Default::default());
    }
    let mut edges = String::from("r.source_channel IS NOT 'work-slack'");
    let mut ep = Vec::new();
    restrict(filters, &mut edges, &mut ep, "r");
    let (ids, _) = bfs_path(db.conn, starts, targets, nodes, (&edges, &ep))?;
    if ids.len() > MAX_PATH {
        return Err(format!("path exceeds {MAX_PATH} entities").into());
    }
    // bfs_path takes the first visible edge in ID order for each pair.
    let sql = format!("{EDGE} FROM relations r WHERE r.source_id=? AND r.target_id=? AND {edges} ORDER BY r.id LIMIT 1");
    let mut rows = Vec::new();
    for pair in ids.windows(2) {
        let params = pair.iter().map(String::as_str).chain(ep.iter().copied());
        rows.push(
            db.one(&sql, params_from_iter(params))?
                .ok_or("missing path edge")?,
        );
    }
    Ok((ids, rows))
}

fn excerpts(db: &Db, terms: &[&str]) -> Result<Vec<Value>> {
    if !table_exists(db.conn, "document_trees")? || !table_exists(db.conn, "tree_nodes")? {
        return Ok(Vec::new());
    }
    const FIELDS: &str = "n.node_id,n.tree_id,n.path,coalesce(nullif(n.summary,''),substr(n.raw_excerpt,1,400)) AS summary,n.raw_excerpt";
    const ACTIVE: &str = "JOIN document_trees d ON d.tree_id=n.tree_id AND d.status='active'";
    if table_exists(db.conn, "tree_node_fts")? {
        let rows = db.all(&format!("SELECT {FIELDS},-tree_node_fts.rank AS score FROM tree_node_fts(?, 'bm25()')
            JOIN tree_nodes n ON n.node_id=tree_node_fts.node_id AND n.tree_id=tree_node_fts.tree_id {ACTIVE}
            ORDER BY tree_node_fts.rank LIMIT 5"),[fts(terms)])?;
        if !rows.is_empty() {
            return Ok(rows);
        }
    }
    Ok(db.all(&format!("SELECT {FIELDS},0.5 AS score FROM tree_nodes n {ACTIVE}
        WHERE EXISTS(SELECT 1 FROM json_each(?) q WHERE instr(lower(n.summary),lower(q.value))
        OR instr(lower(n.path),lower(q.value)) OR instr(lower(n.raw_excerpt),lower(q.value))
        OR instr(lower(n.entity_refs),lower(q.value))) ORDER BY d.created_at DESC,n.node_id LIMIT 5"),[encode(&terms)?])?)
}

pub(super) fn retrieve(
    db: &Db,
    question: &str,
    args: &Value,
    previous: Option<&str>,
) -> Result<Value> {
    // answer::run owns the snapshot, including chat history and scope resolution.
    for key in ["scope_id", "project", "source_channel"] {
        if args.get(key).is_some() {
            text(args, key)?;
        }
    }
    if args["source_channel"]
        .as_str()
        .is_some_and(|s| db.isolated(s.trim()))
    {
        return Err("isolated source channel".into());
    }
    db.validate_scope(args["scope_id"].as_str())?;
    let filters = query::tool_filters(db.conn, args)?;
    let plan = route(question, previous);
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut docs = Vec::new();
    if !plan.terms.is_empty() {
        if matches!(plan.intent, "path_query" | "relation_query") {
            let ids = if plan.intent == "path_query" {
                let (ids, rows) = path(db, &filters, &plan.entities)?;
                edges = rows;
                encode(&ids)?
            } else {
                edges = relations(db, &filters, &plan)?;
                let ids: Vec<_> = edges
                    .iter()
                    .flat_map(|edge| [&edge["source_id"], &edge["target_id"]])
                    .collect();
                encode(&ids)?
            };
            // These IDs were selected under the same snapshot, including both endpoints.
            nodes = db.all(&format!("{ENTITY} json_each(?) p JOIN entities e ON e.id=p.value GROUP BY e.id ORDER BY min(p.key)"),[ids])?;
        } else {
            // Tree metadata has no scope or channel attribution.
            if plan.intent == "longdoc_retrieve"
                && filters.scopes.is_none()
                && filters.channel.is_none()
            {
                docs = excerpts(db, &plan.terms)?;
            }
            if docs.is_empty() {
                nodes = lookup(db, &filters, &plan)?;
            }
        }
    }
    let mut citations = Vec::new();
    for (kind, rows) in [("entity", &mut nodes), ("relation", &mut edges)] {
        for row in rows {
            row["properties"] = match row["properties"].as_str() {
                None | Some("") => json!({}),
                Some(raw) => parse(raw)?,
            };
            let mut citation = json!({"type":kind,"id":row["id"]});
            if let Some(file) = row["properties"]["source_file"].as_str() {
                citation["source_file"] = conversation::clean(file).into();
            }
            citations.push(citation);
        }
    }
    for doc in &docs {
        citations.push(json!({"type":"excerpt","id":doc["node_id"],"node_path":doc["path"]}));
    }
    let mut result = json!({"plan":{"intent":plan.intent,"target_entities":plan.entities,"target_relations":plan.relations,"confidence":plan.confidence}});
    result["entities"] = nodes.into();
    result["relations"] = edges.into();
    result["excerpts"] = docs.into();
    result["citations"] = citations.into();
    Ok(result)
}

#[cfg(test)]
mod tests;
