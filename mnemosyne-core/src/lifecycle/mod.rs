//! Graph and lifecycle transactions on the caller's SQLite connection.

use chrono::{SecondsFormat, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[cfg(not(feature = "host-sqlite"))]
mod answer;
mod backup;
mod changes;
mod code_index;
#[cfg(not(feature = "host-sqlite"))]
mod conversation;
mod document;
#[cfg(not(feature = "host-sqlite"))]
mod retrieval;
#[cfg(feature = "host-sqlite")]
pub use document::index_documents;
pub use document::markdown_sections;
#[cfg(not(feature = "host-sqlite"))]
mod extract;
mod file_changes;
mod graph_write;
#[cfg(not(feature = "host-sqlite"))]
mod ingest;
#[cfg(not(feature = "host-sqlite"))]
mod inputs;
#[cfg(not(feature = "host-sqlite"))]
mod longdoc;
mod migration;
mod numbers;
#[cfg(not(feature = "host-sqlite"))]
mod pages;
use numbers::normalize_numbers;
mod project_index;
mod projection;
#[cfg(not(feature = "host-sqlite"))]
mod publish;
mod registry;
#[cfg(not(feature = "host-sqlite"))]
pub(crate) mod registry_cli;
mod source;
mod storage;
#[cfg(not(feature = "host-sqlite"))]
pub(crate) mod tools;
mod watch;
mod watch_events;
mod wiki;

#[cfg(not(feature = "host-sqlite"))]
pub use {project_index::ScanOptions, watch::Watch};

#[cfg(feature = "host-sqlite")]
pub use watch::watch_project;

#[cfg(feature = "host-sqlite")]
mod driver;
#[cfg(feature = "host-sqlite")]
mod graph_read;
#[cfg(not(feature = "host-sqlite"))]
pub(crate) mod native;
#[cfg(feature = "host-sqlite")]
pub(crate) use driver::ensure_sqlite;
#[cfg(feature = "host-sqlite")]
pub use driver::{
    backup_graph, graph_registry, install_sqlite_driver, lifecycle_apply, migrate_graph,
    render_lifecycle_wiki, write_graph_record,
};
#[cfg(feature = "host-sqlite")]
pub use graph_read::read_graph;

const RESERVED: &[&str] = &[
    "source_file",
    "source_files",
    "evidence",
    "corrections",
    "conflicts",
    "review_required",
];

#[derive(Debug, thiserror::Error)]
enum WriteError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Missing(String),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

type WriteResult<T> = Result<T, WriteError>;

fn invalid(message: impl Into<String>) -> WriteError {
    WriteError::Invalid(message.into())
}

fn text<'a>(obj: &'a Value, key: &str) -> WriteResult<&'a str> {
    obj[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a nonempty string")))
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}

fn parse(s: &str) -> WriteResult<Value> {
    serde_json::from_str(s).map_err(|e| invalid(format!("invalid lifecycle JSON: {e}")))
}

fn encode(value: &impl serde::Serialize) -> WriteResult<String> {
    serde_json::to_string(value).map_err(|e| invalid(e.to_string()))
}

fn sha256(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn digest(value: &impl serde::Serialize) -> WriteResult<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, value).map_err(|e| invalid(e.to_string()))?;
    Ok(format!("{:x}", hash.finalize()))
}

// JSON comparisons in the existing store follow Python numeric equality, including
// nested values. Never coerce large, distinct integers to the same f64.
fn same(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        (Value::Bool(v), Value::Number(n)) | (Value::Number(n), Value::Bool(v)) => {
            n.as_f64() == Some(if *v { 1.0 } else { 0.0 })
        }
        (Value::Number(x), Value::Number(y)) if x.is_f64() || y.is_f64() => {
            match (x.as_f64(), y.as_f64()) {
                (Some(f), Some(g)) if f == g => {
                    (x.is_f64() || x.to_string() == format!("{f:.0}"))
                        && (y.is_f64() || y.to_string() == format!("{g:.0}"))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

struct Db<'db> {
    conn: &'db Connection,
    emit_delta: bool,
    syntax: Option<&'db crate::code::SyntaxCache>,
}

impl<'db> Db<'db> {
    fn new(conn: &'db Connection) -> Self {
        Self {
            conn,
            emit_delta: false,
            syntax: None,
        }
    }

    fn state(&self) -> WriteResult<Value> {
        let mut state = self
            .one(
                "SELECT generation, wiki_dirty FROM lifecycle_state WHERE id=1",
                (),
            )?
            .ok_or_else(|| invalid("missing lifecycle state"))?;
        state["wiki_dirty"] = Value::Bool(state["wiki_dirty"] == 1);
        Ok(state)
    }

    fn generation(&self) -> WriteResult<i64> {
        self.state()?["generation"]
            .as_i64()
            .ok_or_else(|| invalid("invalid generation"))
    }

    fn bump(&self, dirty: bool) -> WriteResult<()> {
        self.write_one("UPDATE lifecycle_state SET generation=generation+1, wiki_dirty=MAX(wiki_dirty,?) WHERE id=1", (dirty,))
    }

    fn isolated(&self, channel: &str) -> bool {
        channel == "work-slack"
    }

    fn validate_scope(&self, scope: Option<&str>) -> WriteResult<()> {
        if let Some(id) = scope {
            if self
                .one(
                    "SELECT 1 FROM scopes WHERE id=? AND source_channel='work-slack'",
                    (id,),
                )?
                .is_some()
            {
                return Err(invalid("isolated scope cannot enter lifecycle graph"));
            }
        }
        Ok(())
    }

    fn enroll(&self, kind: &str, id: &str, scope: Option<&str>) -> WriteResult<()> {
        if let Some(row) = self.one(
            "SELECT scope_id FROM lifecycle_managed WHERE kind=? AND target_id=?",
            (kind, id),
        )? {
            if row["scope_id"].as_str() != scope {
                return Err(invalid("target_id collision across scopes"));
            }
            return Ok(());
        }
        let sql = match kind {
            "entity" => "SELECT * FROM entities WHERE id=?",
            "relation" => "SELECT * FROM relations WHERE id=?",
            _ => return Err(invalid("invalid managed target kind")),
        };
        if let Some(mut row) = self.one(sql, (id,))? {
            if row["scope_id"].as_str() != scope
                || row["source_channel"]
                    .as_str()
                    .is_some_and(|c| self.isolated(c))
            {
                return Err(invalid("legacy target scope/channel collision"));
            }
            let props = row["properties"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("{}");
            row["properties"] = parse(props)?;
            self.write_one(
                "INSERT INTO lifecycle_legacy VALUES (?,?,?)",
                (kind, id, encode(&row)?),
            )?;
        }
        self.write_one(
            "INSERT INTO lifecycle_managed VALUES (?,?,?)",
            (kind, id, scope),
        )
    }

    fn apply_request(&self, request: &Value, canonical: &str) -> WriteResult<String> {
        if !request.is_object() {
            return Err(invalid("request must be an object"));
        }
        self.transaction(true, || {
            self.apply(request, || sha256(canonical), source::Replacement::Full)
        })
    }

    fn prior_job(&self, id: &str, hash: &str, ordered: bool) -> WriteResult<Option<Value>> {
        let sql = if ordered {
            "SELECT request_digest,result FROM lifecycle_jobs WHERE id_size=length(?1) AND job_id=?1"
        } else {
            "SELECT request_digest,result FROM lifecycle_jobs WHERE job_id=?"
        };
        let row = self.one(sql, (id,))?;
        if row.as_ref().is_some_and(|r| r["request_digest"] != hash) {
            return Err(invalid("job_id reused for a different request"));
        }
        Ok(row)
    }

    fn apply(
        &self,
        req: &Value,
        request_hash: impl FnOnce() -> String,
        mode: source::Replacement,
    ) -> WriteResult<String> {
        let action = text(req, "action")?;
        let local = matches!(mode, source::Replacement::Local(_));
        let job = if matches!(action, "replace" | "delete" | "execute") {
            let id = text(req, "job_id")?;
            let hash = request_hash();
            let ordered = self
                .conn
                .prepare_cached(
                    "SELECT 1 FROM pragma_table_info('lifecycle_jobs') WHERE name='id_size'",
                )?
                .exists(())?;
            // Local jobs never replay a response. Let the insert check uniqueness
            // and read the existing digest only on a collision.
            if !local {
                if let Some(row) = self.prior_job(id, &hash, ordered)? {
                    let mut saved = parse(text(&row, "result")?)?;
                    if action == "replace" && req.get("retired").is_some() {
                        saved["source_id"] = req["source_id"].clone();
                    }
                    let mut state = self.state()?;
                    saved["status"] = json!("duplicate");
                    saved["applied_generation"] = saved["generation"].take();
                    saved["generation"] = state["generation"].take();
                    saved["wiki_dirty"] = state["wiki_dirty"].take();
                    return encode(&saved);
                }
            }
            Some((id, hash, ordered))
        } else {
            None
        };
        let mut result = match action {
            "observe" => source::observe(self, req)?,
            "replace" => source::replace(self, req, mode)?,
            "delete" => source::delete(self, req)?,
            "approve" => changes::approve(self, req)?,
            "execute" => changes::execute(self, req)?,
            _ => return Err(invalid("unknown lifecycle action")),
        };
        if local && result["status"] == "duplicate" {
            return Err(invalid("document job already exists"));
        }
        let mut state = self.state()?;
        result["generation"] = state["generation"].take();
        // Replay gets the source from the digest-verified request, not the current
        // revision. Keep the original generation and counts for both replay engines.
        if local
            && req.get("retired").is_some()
            && result["status"] == "applied"
            && state["wiki_dirty"] == true
        {
            let fields = result.as_object_mut().unwrap();
            fields.remove("status");
            fields.remove("source_id");
        } else {
            result["wiki_dirty"] = state["wiki_dirty"].take();
        }
        let response = encode(&result)?;
        if let Some((id, hash, ordered)) = job {
            let sql = if ordered {
                "INSERT INTO lifecycle_jobs(job_id,request_digest,result,completed_at,id_size)
                 VALUES (?,?,?,?,length(?1)) ON CONFLICT(id_size,job_id) DO NOTHING"
            } else {
                "INSERT INTO lifecycle_jobs(job_id,request_digest,result,completed_at)
                 VALUES (?,?,?,?) ON CONFLICT(job_id) DO NOTHING"
            };
            if self.exec(sql, (id, &hash, &response, now()))? != 1 {
                if local && self.prior_job(id, &hash, ordered)?.is_some() {
                    return Err(invalid("document job already exists"));
                }
                return Err(invalid("lifecycle write was not applied"));
            }
        }
        Ok(response)
    }
}
