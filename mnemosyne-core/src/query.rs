//! Translate the local graph DSL to the same operations as KnowledgeGraph.query.
use crate::graph_common::{search_values, table_exists};
use crate::graph_read::{read, Filters, Output};
use crate::Result;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

pub(crate) fn detected_hash() -> Result<Option<String>> {
    let cwd = std::env::current_dir()?.canonicalize()?;
    for dir in cwd.ancestors() {
        if ![
            ".git",
            ".mnemosyne",
            "pyproject.toml",
            "package.json",
            "Cargo.toml",
            "go.mod",
        ]
        .iter()
        .any(|marker| dir.join(marker).exists())
        {
            continue;
        }
        let path = crate::resolved_name(dir)?;
        return Ok(Some(format!("{:x}", Sha256::digest(path.as_bytes()))));
    }
    Ok(None)
}

fn scope_id(db: &Connection, name: &str, kind: Option<&str>) -> rusqlite::Result<Option<String>> {
    // Resolve the first match before checking isolation, even for duplicate names.
    db.query_row(
        "SELECT CASE WHEN source_channel IS NOT 'work-slack' THEN id END
                  FROM scopes WHERE name=?1 AND (?2 IS NULL OR scope_type=?2) LIMIT 1",
        (name, kind),
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

fn visible_scopes(
    db: &Connection,
    id: Option<String>,
    siblings: bool,
) -> rusqlite::Result<Vec<Option<String>>> {
    let Some(id) = id else {
        return Ok(Vec::new());
    };
    // Keep upward and downward walks separate: a common ancestor does not grant siblings.
    let mut stmt = db.prepare("WITH RECURSIVE roots(id) AS (
         SELECT ?1 UNION SELECT id FROM scopes WHERE ?2 AND source_channel IS NOT 'work-slack'
         AND parent_id IS (SELECT parent_id FROM scopes WHERE id=?1)),
       below(id) AS (SELECT id FROM roots UNION SELECT s.id FROM scopes s JOIN below ON s.parent_id=below.id
                     WHERE s.source_channel IS NOT 'work-slack'),
       above(id) AS (SELECT id FROM roots UNION SELECT p.id FROM scopes s JOIN above ON s.id=above.id
                     JOIN scopes p ON p.id=s.parent_id WHERE p.source_channel IS NOT 'work-slack')
       SELECT id FROM below UNION SELECT id FROM above UNION SELECT NULL")?;
    let rows = stmt.query_map((id, siblings), |row| row.get(0))?;
    rows.collect()
}

fn scope_tree(db: &Connection, name: &str) -> Result<Value> {
    let Some(root) = scope_id(db, name, None)? else {
        return Ok(json!({"type":"scope_query", "error":format!("Scope \"{name}\" not found")}));
    };
    let Output::Scopes(rows) = read(
        db,
        "scope",
        std::slice::from_ref(&root),
        &Filters::default(),
    )?
    else {
        return Err("unexpected scope result".into());
    };
    let mut nodes = HashMap::new();
    let mut children = HashMap::<String, Vec<String>>::new();
    for (id, parent, label, kind, count) in rows {
        if id != root {
            if let Some(parent) = parent {
                children.entry(parent).or_default().push(id.clone());
            }
        }
        let node = json!({"id":id, "name":label, "type":kind, "entity_count":count, "children":[]});
        nodes.insert(id, node);
    }
    // Assemble bottom-up without assuming parents have smaller rowids than children.
    let mut order = vec![(&root, 0)];
    let mut index = 0;
    while index < order.len() {
        let (id, depth) = order[index];
        if depth > 128 {
            return Err("scope hierarchy too deep to serialize".into());
        }
        if let Some(ids) = children.get(id) {
            order.extend(ids.iter().map(|child| (child, depth + 1)));
        }
        index += 1;
    }
    for (id, _) in order.into_iter().rev() {
        if let Some(ids) = children.get(id) {
            let nested = ids
                .iter()
                .map(|child| nodes.remove(child).ok_or("missing child scope"))
                .collect::<Result<_, _>>()?;
            nodes.get_mut(id).ok_or("missing parent scope")?["children"] = Value::Array(nested);
        }
    }
    let mut result = json!({"type":"scope_query"});
    result["scope"] = nodes.remove(&root).ok_or("scope disappeared")?;
    Ok(result)
}

pub fn stats(db: &Connection) -> Result<Value> {
    let Output::Stats(n, edges, counts, unique, components) =
        read(db, "stats", &[], &Filters::default())?
    else {
        return Err("unexpected statistics result".into());
    };
    let mut types = HashMap::<String, usize>::new();
    let mut scopes = json!({});
    if table_exists(db, "scopes")? {
        let mut stmt = db.prepare(
            "SELECT s.name,s.scope_type,COUNT(e.id) FROM scopes s
            LEFT JOIN entities e ON e.scope_id=s.id AND e.source_channel IS NOT 'work-slack'
            WHERE s.source_channel IS NOT 'work-slack' GROUP BY s.id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let (name, kind, count): (String, String, usize) = row.try_into()?;
            scopes[name] = json!({"scope_type":kind, "entity_count":count});
            *types.entry(kind).or_default() += 1;
        }
    }
    let density = if unique == 0 || n < 2 {
        json!(0)
    } else {
        json!(unique as f64 / (n as f64 * (n - 1) as f64))
    };
    Ok(
        json!({"entities":n, "relations":edges, "by_type":counts.into_iter().collect::<HashMap<_,_>>(),
        "density":density, "connected_components":components,
        "scopes":{"by_type":types, "entity_counts_per_scope":scopes}}),
    )
}

fn search(db: &Connection, term: &str, filters: &Filters) -> Result<Output> {
    let ranked = search_values(term, true);
    if ranked.is_empty() {
        return Ok(Output::Hits(Vec::new()));
    }
    match read(db, "fts", &ranked, filters) {
        Ok(Output::Missing) => (),
        Err(rusqlite::Error::SqliteFailure(err, _))
            if err.extended_code == rusqlite::ffi::SQLITE_ERROR =>
        {
            ()
        }
        result => return Ok(result?),
    }
    let patterns = search_values(term, false);
    Ok(read(db, "like", &patterns, filters)?)
}

fn record(mut row: Value, properties: Option<String>) -> Result<Value> {
    row["properties"] = match properties.as_deref() {
        None | Some("") => json!({}),
        Some(text) => serde_json::from_str(text)?,
    };
    Ok(row)
}

fn results(kind: &str, rows: Vec<Value>) -> Value {
    let mut result = json!({"type":kind, "count":rows.len()});
    result["results"] = Value::Array(rows);
    result
}

pub fn execute(db: &Connection, text: &str, project: Option<String>, auto: bool) -> Result<Value> {
    execute_filtered(db, text, project, auto, Filters::default())
}

pub(crate) fn execute_filtered(
    db: &Connection,
    text: &str,
    project: Option<String>,
    auto: bool,
    mut filters: Filters,
) -> Result<Value> {
    let mut parts = text.split('@');
    let base = parts.next().unwrap().trim();
    if base.starts_with("scope:") && (filters.scopes.is_some() || filters.channel.is_some()) {
        return Err("scope trees do not accept entity filters".into());
    }
    let mut modifiers = HashMap::new();
    let mut siblings = false;
    for part in parts.map(str::trim) {
        if part.eq_ignore_ascii_case("siblings") {
            siblings = true;
        } else if let Some((key, value)) = part.split_once(':') {
            let key = key.to_ascii_lowercase();
            if !matches!(
                key.as_str(),
                "session" | "project" | "topic" | "channel" | "before" | "after"
            ) {
                return Err(format!("unknown query modifier: {key}").into());
            }
            modifiers.insert(key, value.to_owned());
        } else {
            return Err("expected @key:value or @siblings".into());
        }
    }
    if modifiers.get("channel").is_some_and(|c| c == "work-slack") {
        return Ok(
            json!({"error":"slack_isolated", "hint":"use `mnemosyne-slack query` for work-slack content", "results":[], "count":0}),
        );
    }
    if let Some(name) = project {
        modifiers.entry("project".into()).or_insert(name);
    }
    if let Some(channel) = modifiers.remove("channel") {
        if filters.channel.as_ref().is_some_and(|c| *c != channel) {
            return Err("conflicting source_channel and @channel".into());
        }
        filters.channel = Some(channel);
    }
    filters.after = modifiers.remove("after");
    filters.before = modifiers.remove("before");
    for kind in ["session", "project", "topic"] {
        if let Some(name) = modifiers.get(kind) {
            let visible = visible_scopes(db, scope_id(db, name, Some(kind))?, siblings)?;
            if let Some(scopes) = &mut filters.scopes {
                let allowed: HashSet<_> = visible.into_iter().collect();
                scopes.retain(|id| allowed.contains(id));
            } else {
                filters.scopes = Some(visible);
            }
        }
    }
    if filters.scopes.is_none() && auto && table_exists(db, "projects")? {
        if let Some(hash) = detected_hash()? {
            let selected = db.query_row(
                "SELECT p.scope_id, s.id FROM projects p LEFT JOIN scopes s
                 ON s.id=p.scope_id AND s.source_channel IS NOT 'work-slack' WHERE p.project_hash=?",
                [hash], |r| Ok((r.get::<_, Option<String>>(0)?, r.get(1)?))
            ).optional()?;
            if let Some((registered, visible)) = selected {
                if registered.as_deref().unwrap_or_default().is_empty() {
                    return Err(format!(
                        "project is registered without a scope in {}. Pass --project NAME to choose a scope or --global to search all projects.",
                        db.path().unwrap_or(":memory:")
                    ).into());
                }
                filters.scopes = Some(visible_scopes(db, visible, siblings)?);
            }
        }
    }
    if let Some(name) = base.strip_prefix("scope:") {
        return scope_tree(db, name.trim());
    }
    let (op, arg) = base.split_once(':').unwrap_or(("", ""));
    let data =
        match op {
            "entity" => {
                let (kind, name) = arg.split_once('[').unwrap_or((arg, ""));
                let name = name.trim_end_matches(']');
                let mut args = vec![kind.to_owned()];
                let wildcard = name.contains('*');
                if wildcard {
                    let mut pattern = String::with_capacity(name.len());
                    for c in name.chars() {
                        if matches!(c, '\\' | '%' | '_') {
                            pattern.push('\\');
                        }
                        pattern.push(if c == '*' { '%' } else { c });
                    }
                    args.push(pattern);
                } else if !name.is_empty() {
                    args.push(name.to_owned());
                }
                read(
                    db,
                    if wildcard { "wildcard" } else { "entity" },
                    &args,
                    &filters,
                )?
            }
            "relation" => {
                let mut args = Vec::new();
                if let Some((kind, endpoints)) = arg.split_once('(') {
                    let (a, b) = endpoints
                        .trim_end_matches(')')
                        .split_once(',')
                        .ok_or("expected relation:TYPE(FROM,TO)")?;
                    args.extend([kind.to_owned(), a.trim().to_owned(), b.trim().to_owned()]);
                } else {
                    args.push(arg.to_owned());
                }
                read(db, "relation", &args, &filters)?
            }
            "search" => search(db, arg.trim(), &filters)?,
            "path" => {
                let arg = arg.trim();
                let endpoints = arg
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
                    .unwrap_or(arg);
                let (a, b) = endpoints.split_once(',').ok_or("expected path:FROM,TO")?;
                let names = [a.trim().to_owned(), b.trim().to_owned()];
                let found = read(db, "path", &names, &filters)?;
                if let Output::Path(ids, labels) = &found {
                    if !ids.is_empty() {
                        let edges: Vec<_> = ids.windows(2).zip(labels).map(|(pair,label)|
                        json!({"from":pair[0], "to":pair[1], "relation":label})).collect();
                        let mut result = json!({"type":"path", "path":ids, "length":edges.len()});
                        result["edges"] = Value::Array(edges);
                        return Ok(result);
                    }
                }
                let error = if matches!(found, Output::Missing) {
                    "Entity not found"
                } else {
                    "No path found"
                };
                return Ok(json!({"error":error, "source":names[0], "target":names[1]}));
            }
            _ => return Ok(json!({"error":"Unknown query format"})),
        };
    format_rows(data, arg.trim())
}

pub(crate) fn tool_filters(db: &Connection, args: &Value) -> Result<Filters> {
    let mut filters = Filters {
        channel: args["source_channel"].as_str().map(str::to_owned),
        ..Filters::default()
    };
    if let Some(name) = args["project"].as_str() {
        filters.scopes = Some(visible_scopes(
            db,
            scope_id(db, name, Some("project"))?,
            false,
        )?);
    }
    if let Some(id) = args["scope_id"].as_str() {
        let exact = Some(id.to_owned());
        match &mut filters.scopes {
            Some(scopes) => scopes.retain(|scope| scope == &exact),
            None => filters.scopes = Some(vec![exact]),
        }
    }
    Ok(filters)
}

pub(crate) fn search_term(db: &Connection, term: &str, filters: &Filters) -> Result<Value> {
    format_rows(search(db, term, filters)?, term)
}

fn format_rows(data: Output, term: &str) -> Result<Value> {
    Ok(match data {
        Output::Entities(rows) => results("entity_query", rows.into_iter().map(|(id,kind,name,p,_,_,version,scope,channel)|
            record(json!({"id":id,"type":kind,"name":name,"version":version,"scope_id":scope,"source_channel":channel}), p)).collect::<Result<_>>()?),
        Output::Relations(rows) => results("relation_query", rows.into_iter().map(|(id,src,dst,kind,p,_,version,scope,channel)|
            record(json!({"id":id,"source_id":src,"target_id":dst,"type":kind,"version":version,"scope_id":scope,"source_channel":channel}), p)).collect::<Result<_>>()?),
        Output::Hits(rows) => {
            let mut out = results("search", rows.into_iter().map(|(id,kind,name,p,scope,channel)|
                record(json!({"id":id,"type":kind,"name":name,"scope_id":scope,"source_channel":channel}), p)).collect::<Result<_>>()?);
            out["term"] = json!(term);
            out
        }
        _ => return Err("unexpected graph result".into()),
    })
}
