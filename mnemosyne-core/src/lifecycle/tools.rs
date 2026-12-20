//! Local graph operations for a long-lived agent session. Only the host selects the database.
use super::*;
use crate::{graph_common::VISIBLE_ENTITY, query, Result};
use rusqlite::params_from_iter;
use std::path::PathBuf;

#[cfg(feature = "cli")]
mod http;
#[cfg(feature = "cli")]
pub mod operations;

pub struct GraphTools(Connection, Option<PathBuf>);

const ENTITY: &str = "SELECT e.id,e.type,e.name,e.properties,e.created_at,e.updated_at,e.version,e.scope_id,e.source_channel FROM entities e WHERE ";

fn decode(row: &mut Value) -> WriteResult<()> {
    row["properties"] = match row["properties"].as_str() {
        None | Some("") => json!({}),
        Some(raw) => parse(raw)?,
    };
    Ok(())
}

fn entity(db: &Db, id: &str) -> WriteResult<Value> {
    let mut row = db
        .one(&format!("{ENTITY}{VISIBLE_ENTITY} AND e.id=?"), [id])?
        .ok_or_else(|| WriteError::Missing(format!("Entity not found: {id}")))?;
    db.validate_scope(row["scope_id"].as_str())?;
    decode(&mut row)?;
    Ok(row)
}

fn history(db: &Db, id: &str) -> WriteResult<Vec<Value>> {
    let mut rows = db.all("SELECT entity_id,type,name,properties,changed_at,change_type,version FROM entity_history WHERE entity_id=? ORDER BY version DESC", [id])?;
    rows.iter_mut().try_for_each(decode)?;
    Ok(rows)
}

fn list(db: &Db, args: &Value, limit: usize) -> Result<Value> {
    let filters = query::tool_filters(db.conn, args)?;
    let mut sql = format!("{ENTITY}{VISIBLE_ENTITY}");
    let mut params = Vec::new();
    filters.append(&mut sql, &mut params, "e", false);
    if let Some(kind) = args["type"].as_str() {
        sql.push_str(" AND e.type=?");
        params.push(kind);
    }
    sql.push_str(" ORDER BY e.rowid LIMIT ?");
    let count = limit.saturating_add(1).min(i64::MAX as usize).to_string();
    params.push(&count);
    let mut rows = db.all(&sql, params_from_iter(params))?;
    let truncated = rows.len() > limit;
    rows.truncate(limit);
    rows.iter_mut().try_for_each(decode)?;
    let mut result = json!({"count":rows.len(),"truncated":truncated});
    result["entities"] = rows.into();
    Ok(result)
}

pub(super) fn requires_review(kind: &str) -> bool {
    matches!(
        kind,
        "requirement" | "decision" | "risk" | "conflict" | "blocker" | "release"
    )
}

fn mutate(db: &Db, tool: &str, mut args: Value) -> WriteResult<Value> {
    let update = tool == "mnemosyne_update_entity";
    let relation = tool == "mnemosyne_create_relation";
    let id = text(&args, if update { "entity_id" } else { "id" })?.to_owned();
    let fields = args
        .as_object_mut()
        .ok_or_else(|| invalid("expected arguments object"))?;
    let approved = fields.remove("auto_write") == Some(Value::Bool(true));
    let project = fields.remove("project");
    let mut previous_review = None;
    if update {
        let mut old = entity(db, &id)?;
        if !approved && requires_review(text(&old, "type")?) {
            previous_review = Some(old["type"].clone());
        }
        for key in ["scope_id", "source_channel"] {
            if fields.remove(key).is_some_and(|v| v != old[key]) {
                return Err(invalid("updates cannot change scope or channel"));
            }
        }
        fields.remove("entity_id");
        fields.insert("id".into(), json!(id));
        for key in ["type", "name", "properties", "scope_id"] {
            fields.entry(key).or_insert_with(|| old[key].take());
        }
    } else {
        fields
            .entry("source_channel")
            .or_insert_with(|| json!("mcp"));
    }
    if let Some(name) = project {
        let scope = db.one("SELECT id FROM scopes WHERE name=? AND scope_type='project' AND source_channel IS NOT 'work-slack'", [name.as_str().ok_or_else(|| invalid("expected project name"))?])?
            .ok_or_else(|| invalid("unknown project"))?;
        if fields
            .entry("scope_id")
            .or_insert_with(|| scope["id"].clone())
            != &scope["id"]
        {
            return Err(invalid("project and scope differ"));
        }
    }
    if update {
        fields.remove("scope_id");
    }
    if !relation
        && !approved
        && (previous_review.is_some() || requires_review(text(&args, "type")?))
    {
        return Ok(
            json!({"status":"review_pending","entity_id":id,"entity_type":previous_review.as_ref().unwrap_or(&args["type"]),"review_required":true,"message":"Review required before writing; pass auto_write=true to approve."}),
        );
    }
    args["kind"] = if relation { "relation" } else { "entity" }.into();
    args["action"] = if update { "update" } else { "create" }.into();
    normalize_numbers(&mut args)?;
    let record = native::record(&args)?;
    db.validate_record(&record)?;
    record.write(db)?;
    if relation {
        let mut row = db.one("SELECT id,source_id,target_id,relation_type,properties,created_at,version,scope_id,source_channel FROM relations WHERE id=?", [&id])?.ok_or_else(|| invalid("missing new relation"))?;
        decode(&mut row)?;
        return Ok(row);
    }
    let mut row = entity(db, &id)?;
    if update {
        let versions = history(db, &id)?;
        row["history_count"] = versions.len().into();
        row["history"] = versions.into();
    }
    Ok(row)
}

impl GraphTools {
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let path = match path {
            Some(p) => p,
            None => crate::service::default_db()?,
        };
        Ok(Self(native::writer(&path)?, None))
    }

    pub fn read_only(path: Option<PathBuf>) -> Result<Self> {
        Ok(Self(crate::service::reader(path)?, None))
    }

    /// Only the host may opt into sending questions and evidence to an executable.
    pub fn with_answer_model(mut self, path: Option<PathBuf>) -> Self {
        self.1 = path;
        self
    }

    /// Host-only entry point: model executables are never selected by an MCP argument.
    pub fn ingest(&self, action: &str, args: Value, model: Option<&str>) -> Result<Value> {
        ingest::run(&Db::new(&self.0), action, args, model)
    }

    pub fn wiki(&self, action: &str, args: &Value) -> Result<Value> {
        let db = Db::new(&self.0);
        if action == "doctor" {
            let status = pages::run(&db, "status", args)?;
            let lint = pages::run(&db, "lint", args)?;
            return Ok(json!({"ok":lint["ok"],"status":status,"lint":lint}));
        }
        pages::run(&db, action, args)
    }

    /// Invoke a tool after validating arguments against its advertised schema.
    pub fn call(&self, tool: &str, args: Value) -> Result<Value> {
        match tool {
            "mnemosyne_ask" | "mnemosyne_chat" => {
                return answer::run(&self.0, tool == "mnemosyne_chat", args, self.1.as_deref());
            }
            "mnemosyne_add" | "mnemosyne_update" | "mnemosyne_extract" => {
                return self.ingest(&tool["mnemosyne_".len()..], args, None);
            }
            "mnemosyne_wiki_status"
            | "mnemosyne_wiki_lint"
            | "mnemosyne_wiki_rebuild"
            | "mnemosyne_wiki_prune" => {
                return self.wiki(&tool["mnemosyne_wiki_".len()..], &args);
            }
            _ => {}
        }
        if matches!(
            tool,
            "mnemosyne_create_entity" | "mnemosyne_update_entity" | "mnemosyne_create_relation"
        ) {
            let db = Db::new(&self.0);
            return Ok(db.transaction(false, || mutate(&db, tool, args))?);
        }
        let tx = self.0.unchecked_transaction()?;
        let db = Db::new(&tx);
        let limit = |default| args["limit"].as_u64().unwrap_or(default) as usize;
        match tool {
            "mnemosyne_stats" => {
                let mut stats = query::stats(&tx)?;
                stats["db_size_bytes"] =
                    std::fs::metadata(tx.path().ok_or("missing database path")?)?
                        .len()
                        .into();
                Ok(stats)
            }
            "mnemosyne_get_entity" => {
                let id = text(&args, "entity_id")?;
                let mut row = entity(&db, id)?;
                row["history"] = history(&db, id)?.into();
                Ok(row)
            }
            "mnemosyne_list_entities" => list(&db, &args, limit(100)),
            "mnemosyne_query" => query::execute_filtered(
                &tx,
                text(&args, "query")?,
                None,
                false,
                query::tool_filters(&tx, &args)?,
            ),
            "mnemosyne_search" => {
                let mut result = query::search_term(
                    &tx,
                    text(&args, "term")?,
                    &query::tool_filters(&tx, &args)?,
                )?;
                let rows = result["results"]
                    .as_array_mut()
                    .ok_or("unexpected search response")?;
                let truncated = rows.len() > limit(50);
                rows.truncate(limit(50));
                result["count"] = rows.len().into();
                result["truncated"] = truncated.into();
                Ok(result)
            }
            _ => Err("unknown graph tool".into()),
        }
    }
}
