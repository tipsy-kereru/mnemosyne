//! HTTP adapters for the same graph mutations and offline answers as stdio.
use super::*;
use crate::graph_common::{table_exists, VISIBLE_RELATIONS};

fn error(status: u16, code: &str, message: &str) -> (u16, Value) {
    (
        status,
        json!({"error":code,"message":message,"status":status}),
    )
}

fn missing() -> WriteError {
    WriteError::Missing("Resource not found".into())
}

fn failure(err: Box<dyn std::error::Error>) -> (u16, Value) {
    let write = err.downcast_ref::<WriteError>();
    let message = err.to_string();
    if matches!(write, Some(WriteError::Missing(_))) || message == "chat session not found" {
        return error(404, "NOT_FOUND", &message);
    }
    let sql = match write {
        Some(WriteError::Sql(e)) => Some(e),
        _ => err.downcast_ref::<rusqlite::Error>(),
    };
    if sql.and_then(rusqlite::Error::sqlite_error_code)
        == Some(rusqlite::ErrorCode::ConstraintViolation)
        || message == "chat history changed; retry the message"
    {
        return error(409, "CONFLICT", "Conflicting record or session revision");
    }
    if sql.is_some() || matches!(write, Some(WriteError::Io(_))) || err.is::<std::io::Error>() {
        return error(
            500,
            "INTERNAL_ERROR",
            "Database or filesystem operation failed",
        );
    }
    error(422, "VALIDATION_ERROR", &message)
}

// HTTP does not pass through the MCP schema validator. Accept only public fields,
// including on updates (native records can also carry trusted lifecycle options).
fn validate(args: &Value, keys: &[&str], scoped: bool) -> WriteResult<()> {
    for (key, value) in args
        .as_object()
        .ok_or_else(|| invalid("expected an object"))?
    {
        let field = key.as_str();
        let allowed = keys.contains(&field)
            || scoped && matches!(field, "project" | "scope_id" | "source_channel");
        let valid = match field {
            "auto_write" => value.is_boolean(),
            "properties" => value.is_object(),
            _ => value.as_str().is_some_and(|s| !s.trim().is_empty()),
        };
        if !allowed || !valid {
            return Err(invalid(format!("invalid argument: {key}")));
        }
    }
    Ok(())
}

impl GraphTools {
    pub fn http(&self, method: &str, path: &[String], params: Value, body: Value) -> (u16, Value) {
        self.route(method, path, params, body)
            .unwrap_or_else(failure)
    }

    fn route(
        &self,
        method: &str,
        path: &[String],
        mut params: Value,
        mut body: Value,
    ) -> Result<(u16, Value)> {
        let (resource, tail) = path.split_first().ok_or_else(missing)?;
        if path.iter().any(String::is_empty) {
            return Err(missing().into());
        }
        let writing = matches!(method, "POST" | "PUT");
        validate(if writing { &params } else { &body }, &[], false)?;
        let db = Db::new(&self.0);
        let mut status = 200;
        let data = match (method, resource.as_str(), tail) {
            ("GET", "health", []) => {
                validate(&params, &[], false)?;
                json!({"status":"ok","version":env!("CARGO_PKG_VERSION")})
            }
            ("GET", "stats", []) => {
                validate(&params, &[], false)?;
                self.call("mnemosyne_stats", params)?
            }
            ("GET", "projects", []) => {
                validate(&params, &[], false)?;
                collection("projects", db.projects(None)?)
            }
            ("GET", "projects", [hash]) => {
                validate(&params, &[], false)?;
                db.projects(Some(hash))?.pop().ok_or_else(missing)?
            }
            ("GET", "entities" | "relations", [] | [_]) => {
                let tx = self.0.unchecked_transaction()?;
                records(&Db::new(&tx), resource, tail.first(), &params)?
            }
            ("POST", "entities" | "relations", []) | ("PUT", "entities", [_]) => {
                let tool = if method == "PUT" {
                    validate(&body, &["type", "name", "properties", "auto_write"], true)?;
                    body["entity_id"] = tail[0].as_str().into();
                    "mnemosyne_update_entity"
                } else {
                    status = 201;
                    let relation = resource == "relations";
                    if relation {
                        validate(
                            &body,
                            &[
                                "id",
                                "source_id",
                                "target_id",
                                "relation_type",
                                "properties",
                            ],
                            true,
                        )?;
                    } else {
                        validate(
                            &body,
                            &["id", "type", "name", "properties", "auto_write"],
                            true,
                        )?;
                        // Curated records may return before native::record checks the name.
                        text(&body, "name")?;
                    }
                    if body.get("source_channel").is_none() {
                        body["source_channel"] = "api".into();
                    }
                    if relation {
                        "mnemosyne_create_relation"
                    } else {
                        "mnemosyne_create_entity"
                    }
                };
                let row = self.call(tool, body)?;
                if row["review_required"] == true {
                    status = 202;
                }
                row
            }
            ("POST", "query", []) => {
                validate(&body, &["query"], true)?;
                self.call("mnemosyne_query", body)?
            }
            ("GET", "search", []) => {
                validate(&params, &["q", "limit"], true)?;
                text(&params, "q")?;
                params["term"] = params["q"].take();
                if let Some(value) = params["limit"].as_str() {
                    let limit = value
                        .parse::<i64>()
                        .ok()
                        .filter(|&n| n > 0)
                        .ok_or_else(|| invalid("invalid limit"))?;
                    params["limit"] = limit.into();
                }
                self.call("mnemosyne_search", params)?
            }
            ("GET", "wiki", [action]) if matches!(action.as_str(), "status" | "lint") => {
                validate(&params, &["wiki_root"], false)?;
                self.wiki(action, &params)?
            }
            ("POST", "ask" | "chat", []) => {
                let chat = resource == "chat";
                let field = if chat { "message" } else { "question" };
                validate(
                    &body,
                    if chat {
                        &["message", "session_id"]
                    } else {
                        &["question"]
                    },
                    true,
                )?;
                if text(&body, field)?.len() > 8192 {
                    return Err(invalid(format!("'{field}' exceeds 8192 bytes")).into());
                }
                if let Some(id) = body["session_id"].as_str() {
                    sessions(&db, Some(id), body["project"].as_str())?
                        .pop()
                        .ok_or_else(missing)?;
                }
                self.call(
                    if chat {
                        "mnemosyne_chat"
                    } else {
                        "mnemosyne_ask"
                    },
                    body,
                )?
            }
            ("GET", "chat", [name] | [name, _]) | ("DELETE", "chat", [name, _])
                if name == "sessions" =>
            {
                validate(&params, &["project"], false)?;
                let id = tail.get(1).map(String::as_str);
                let project = params["project"].as_str();
                if method == "DELETE" {
                    let id = &tail[1];
                    db.write_transaction(false, || {
                        let row = sessions(&db, Some(id), project)?.pop().ok_or_else(missing)?;
                        let status = if row["status"] == "active" {
                            db.write_one("UPDATE chat_sessions SET status='archived' WHERE session_id=? AND status='active'", [id])?;
                            "archived"
                        } else { "already-archived" };
                        Ok(json!({"session_id":id,"status":status,"deleted":false}))
                    })?
                } else {
                    let tx = self.0.unchecked_transaction()?;
                    let db = Db::new(&tx);
                    let mut rows = sessions(&db, id, project)?;
                    if let Some(id) = id {
                        let session = rows.pop().ok_or_else(missing)?;
                        let mut data = collection("turns", turns(&db, id)?);
                        data["session"] = session;
                        data
                    } else {
                        collection("sessions", rows)
                    }
                }
            }
            _ => return Err(missing().into()),
        };
        Ok((status, data))
    }
}

fn collection(key: &str, rows: Vec<Value>) -> Value {
    let mut result = json!({"count":rows.len()});
    result[key] = rows.into();
    result
}

fn records(db: &Db, resource: &str, id: Option<&String>, args: &Value) -> Result<Value> {
    let relation = resource == "relations";
    validate(
        args,
        if relation {
            &["source", "target", "type"]
        } else {
            &["type"]
        },
        true,
    )?;
    let filters = query::tool_filters(db.conn, args)?;
    let mut sql = if relation {
        format!("SELECT r.id,r.source_id,r.target_id,r.relation_type,r.properties,r.created_at,r.version,r.scope_id,r.source_channel {VISIBLE_RELATIONS}")
    } else {
        format!("{ENTITY}{VISIBLE_ENTITY}")
    };
    let mut values = Vec::new();
    let aliases: &[&str] = if relation { &["r", "s", "t"] } else { &["e"] };
    for alias in aliases {
        filters.append(&mut sql, &mut values, alias, *alias != aliases[0]);
        sql.push_str(&format!(" AND NOT EXISTS(SELECT 1 FROM scopes sc WHERE sc.id={alias}.scope_id AND sc.source_channel='work-slack')"));
    }
    for (value, condition) in [
        (
            id.map(String::as_str),
            if relation {
                " AND r.id=?"
            } else {
                " AND e.id=?"
            },
        ),
        (
            args["type"].as_str(),
            if relation {
                " AND r.relation_type=?"
            } else {
                " AND e.type=?"
            },
        ),
        (args["source"].as_str(), " AND r.source_id=?"),
        (args["target"].as_str(), " AND r.target_id=?"),
    ] {
        if let Some(value) = value {
            sql.push_str(condition);
            values.push(value);
        }
    }
    sql.push_str(if relation {
        " ORDER BY r.rowid"
    } else {
        " ORDER BY e.rowid"
    });
    let mut rows = db.all(&sql, params_from_iter(values))?;
    rows.iter_mut().try_for_each(decode)?;
    if id.is_some() {
        return Ok(rows.pop().ok_or_else(missing)?);
    }
    Ok(collection(resource, rows))
}

// Old ChatStore schemas lack optional columns. Reads never create or migrate them.
fn has_column(db: &Db, table: &str, name: &str) -> WriteResult<bool> {
    Ok(db
        .conn
        .prepare_cached("SELECT 1 FROM pragma_table_info(?) WHERE name=?")?
        .exists((table, name))?)
}

fn sessions(db: &Db, id: Option<&str>, project: Option<&str>) -> WriteResult<Vec<Value>> {
    if !table_exists(db.conn, "chat_sessions")? {
        return Ok(Vec::new());
    }
    let mut sql = String::from("SELECT * FROM (SELECT session_id,created_at,status");
    for field in ["project_hash", "scope_id", "source_channel"] {
        sql.push(',');
        if !has_column(db, "chat_sessions", field)? {
            sql.push_str("NULL AS ");
        }
        sql.push_str(field);
    }
    sql.push_str(
        " FROM chat_sessions) c WHERE project_hash IS ?1 AND source_channel IS NOT 'work-slack'
        AND NOT EXISTS (SELECT 1 FROM scopes s WHERE s.source_channel='work-slack'
            AND (s.id=c.scope_id OR (s.scope_type='project' AND s.name=c.project_hash)))",
    );
    if let Some(id) = id {
        sql.push_str(" AND session_id=?2");
        db.all(&sql, (project, id))
    } else {
        sql.push_str(" AND status='active' ORDER BY created_at DESC");
        db.all(&sql, [project])
    }
}

fn turns(db: &Db, id: &str) -> WriteResult<Vec<Value>> {
    let purged = if has_column(db, "chat_turns", "retention_purged_at")? {
        "retention_purged_at IS NOT NULL"
    } else {
        "0"
    };
    let mut rows = db.all(
        &format!(
            "SELECT turn_id,session_id,role,created_at,
        CASE WHEN {purged} THEN '[retention-purged]' ELSE content END AS content,
        CASE WHEN {purged} THEN NULL ELSE citations END AS citations
        FROM chat_turns WHERE session_id=? ORDER BY created_at,rowid"
        ),
        [id],
    )?;
    for row in &mut rows {
        row["citations"] = row["citations"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
            .unwrap_or_default()
            .into();
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Result<GraphTools> {
        let conn = Connection::open_in_memory()?;
        migration::initialize(&conn)?;
        Ok(GraphTools(conn, None))
    }

    #[test]
    fn curated_update_cannot_bypass_approval_or_replace_scope() -> Result<()> {
        let graph = graph()?;
        let create = |body| graph.http("POST", &["entities".into()], json!({}), body);
        let path = ["entities".into(), "d".into()];
        let update = |body| graph.http("PUT", &path, json!({}), body);
        let mut body = json!({"id":"d","type":"decision","name":"one","scope_id":"s"});
        assert_eq!(create(body.clone()).0, 202);
        assert_eq!(graph.http("GET", &path, json!({}), json!({})).0, 404);
        body["auto_write"] = true.into();
        assert_eq!(create(body.clone()).0, 201);
        assert_eq!(create(body).0, 409);
        assert_eq!(update(json!({"type":"task"})).0, 202);
        for key in [
            "id",
            "entity_id",
            "kind",
            "action",
            "source_content",
            "scope_id",
            "source_channel",
        ] {
            let mut args = json!({"auto_write":true});
            args[key] = "other".into();
            assert_eq!(update(args).0, 422, "{key}");
        }
        let (status, updated) = update(json!({"name":"two","auto_write":true}));
        assert_eq!(status, 200);
        assert_eq!(updated["scope_id"], "s");
        assert_eq!(updated["source_channel"], "api");
        assert_eq!(updated["version"], 2);
        assert_eq!(updated["history"][1]["name"], "one");
        Ok(())
    }

    #[test]
    fn relation_visibility_includes_both_endpoints() -> Result<()> {
        let graph = graph()?;
        graph.0.execute_batch("INSERT INTO entities(id,name,type,created_at,updated_at,scope_id,source_channel) VALUES
            ('a','a','task','','','s','code'),('b','b','task','','','s','code'),
            ('x','x','task','','','t','code'),('h','h','task','','','s','work-slack');
            INSERT INTO relations(id,source_id,target_id,relation_type,created_at,scope_id,source_channel) VALUES
            ('foreign','a','x','calls','','s','code'),('through','a','h','calls','','s','code'),
            ('hidden','a','b','calls','','s','work-slack');")?;
        let path = ["relations".into()];
        let create = |target| {
            graph.http("POST",&path,json!({}),json!({"id":"ok","source_id":"a","target_id":target,"relation_type":"calls","scope_id":"s"}))
        };
        assert_eq!(create("h").0, 422);
        assert_eq!(create("x").0, 422);
        assert_eq!(create("b").0, 201);
        let (_, listed) = graph.http(
            "GET",
            &path,
            json!({"scope_id":"s","type":"calls","source":"a"}),
            json!({}),
        );
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["relations"][0]["id"], "ok");
        for id in ["through", "hidden"] {
            assert_eq!(
                graph
                    .http(
                        "GET",
                        &["relations".into(), id.into()],
                        json!({}),
                        json!({})
                    )
                    .0,
                404
            );
        }
        Ok(())
    }

    #[test]
    fn chat_reads_do_not_migrate_and_invalid_requests_do_not_infer() -> Result<()> {
        let graph = graph()?;
        let list = ["chat".into(), "sessions".into()];
        assert_eq!(graph.http("GET", &list, json!({}), json!({})).1["count"], 0);
        for (route, body) in [
            ("ask", json!({"question":"가".repeat(2731)})),
            ("chat", json!({"message":"a".repeat(8193)})),
            ("ask", json!({"question":"x","model":"other"})),
            ("chat", json!({"message":"x","executable":"other"})),
        ] {
            let (status, error) = graph.http("POST", &[route.into()], json!({}), body);
            assert_eq!(status, 422);
            assert_eq!(error["error"], "VALIDATION_ERROR");
        }
        assert!(!table_exists(&graph.0, "chat_sessions")?);
        Ok(())
    }

    #[test]
    fn archive_requires_owner_and_preserves_turns() -> Result<()> {
        let graph = graph()?;
        let db = Db::new(&graph.0);
        let owner = json!({"project":"owner"});
        let mut answer = json!({"answer":"reply","citations":[{"id":"a","type":"entity"}]});
        conversation::load(&db, &mut owner.clone())?.save(&db, "hello", &mut answer)?;
        let id = answer["session_id"].as_str().unwrap();
        let path = ["chat".into(), "sessions".into(), id.into()];
        let request = |method, params| graph.http(method, &path, params, json!({}));
        for params in [json!({}), json!({"project":"other"})] {
            assert_eq!(request("GET", params.clone()).0, 404);
            assert_eq!(request("DELETE", params).0, 404);
        }
        assert_eq!(
            graph
                .http(
                    "POST",
                    &["chat".into()],
                    json!({}),
                    json!({"message":"resume","session_id":id,"project":"other"})
                )
                .0,
            404
        );
        assert_eq!(graph.http("POST", &path, json!({}), json!({})).0, 404);
        assert_eq!(
            request("GET", owner.clone()).1["session"]["status"],
            "active"
        );
        let (_, archived) = request("DELETE", owner.clone());
        assert_eq!(archived["deleted"], false);
        assert_eq!(archived["status"], "archived");
        assert_eq!(
            request("DELETE", owner.clone()).1["status"],
            "already-archived"
        );
        assert_eq!(
            graph.http("GET", &path[..2], owner.clone(), json!({})).1["count"],
            0
        );
        let (_, data) = request("GET", owner);
        assert_eq!(data["count"], 2);
        assert_eq!(data["turns"][1]["citations"], answer["citations"]);
        Ok(())
    }
}
