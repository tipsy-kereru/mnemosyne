//! Explicit file targets only. Never create a database as a side effect of a mutation.
use super::*;
use crate::{Lifecycle, Result};
use graph_write::{Fields, Record};
use rusqlite::OpenFlags;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn writer(path: &Path) -> Result<Connection> {
    if !path.is_file() || path == Path::new(":memory:") {
        return Err(format!("expected an existing graph database: {}", path.display()).into());
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(Duration::from_secs(30))?;
    conn.set_prepared_statement_cache_capacity(64);
    projection::register(&conn)?;
    // Match KnowledgeGraph: projection handles blocked relations during replacement.
    conn.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA synchronous=NORMAL")?;
    Ok(conn)
}

#[derive(clap::Subcommand)]
pub(crate) enum Ingest {
    /// Watch a registered code project and emit one JSON line per batch.
    Watch(watch::Watch),
    /// Print code declarations as JSON, without writing a database.
    Extract {
        path: PathBuf,
        #[arg(long)]
        scope_id: Option<String>,
        #[arg(long, default_value = "cli")]
        source_channel: String,
        #[arg(long)]
        exclude: Vec<PathBuf>,
    },
    /// Store local documents and their history. Use a dedicated graph.
    Index {
        path: PathBuf,
        #[arg(long)]
        db_path: PathBuf,
        #[arg(long)]
        scope_id: Option<String>,
        #[arg(long, default_value = "cli")]
        source_channel: String,
        #[arg(long)]
        exclude: Vec<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        /// Index code structure instead of Markdown/text.
        #[arg(long)]
        code: bool,
        /// Link files and replace one complete, registered project snapshot.
        #[arg(long, requires = "code")]
        project_graph: bool,
        #[command(flatten)]
        scan: project_index::ScanOptions,
    },
}

pub(crate) fn ingest(action: Ingest) -> Result<Value> {
    let (path, db_path, scope_id, source_channel, exclude, dry_run, code, project_graph, scan) =
        match action {
            Ingest::Watch(options) => return options.run(),
            Ingest::Extract {
                path,
                scope_id,
                source_channel,
                exclude,
            } => {
                return crate::code::extract(&path, scope_id.as_deref(), &source_channel, &exclude);
            }
            Ingest::Index {
                path,
                db_path,
                scope_id,
                source_channel,
                exclude,
                dry_run,
                code,
                project_graph,
                scan,
            } => (
                path,
                db_path,
                scope_id,
                source_channel,
                exclude,
                dry_run,
                code,
                project_graph,
                scan,
            ),
        };
    let index = |conn: &Connection| -> Result<Value> {
        Ok(Db {
            conn,
            emit_delta: false,
        }
        .index_documents(
            &path,
            scope_id.as_deref(),
            &source_channel,
            &exclude,
            dry_run,
            code,
            project_graph,
            &scan,
            None,
        )?)
    };
    if dry_run {
        crate::read_graph(Some(db_path), index)
    } else {
        index(&writer(&db_path)?)
    }
}

pub(crate) fn init(path: &Path) -> Result<Value> {
    if path == Path::new(":memory:") {
        return Err("init requires a persistent database path".into());
    }
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.create_new(true).write(true).open(path)?;
    let mut conn = writer(path)?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL")?;
    let tx = conn.transaction()?;
    migration::initialize(&tx)?;
    tx.commit()?;
    Ok(json!({"status":"initialized"}))
}

pub(crate) fn backup(path: &Path) -> Result<Value> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(json!({"status": "backed_up", "backup_path": super::backup::graph(&conn)?}))
}

pub(crate) fn migrate(path: &Path) -> Result<Value> {
    let conn = writer(path)?;
    let db = Db {
        conn: &conn,
        emit_delta: false,
    };
    let path = db.migrate_graph()?;
    let status = if path.is_some() {
        "migrated"
    } else {
        "current"
    };
    Ok(json!({"status":status, "backup_path":path}))
}

fn request(path: &Path) -> Result<Value> {
    let mut raw = String::new();
    if path == Path::new("-") {
        io::stdin().read_to_string(&mut raw)?;
    } else {
        raw = fs::read_to_string(path)?;
    }
    let mut value = parse(&raw)?;
    normalize_numbers(&mut value)?;
    Ok(value)
}

fn record(req: &Value) -> WriteResult<Record> {
    let create = match text(req, "action")? {
        "create" => true,
        "update" => false,
        _ => return Err(invalid("expected create or update")),
    };
    let kind = text(req, "kind")?;
    let field = |key| text(req, key).map(str::to_owned);
    let fields = match kind {
        "entity" => Fields::Entity(field("type")?, field("name")?),
        "relation" if create => Fields::Relation(
            field("source_id")?,
            field("target_id")?,
            field("relation_type")?,
        ),
        "relation" => Fields::RelationUpdate,
        _ => return Err(invalid("expected entity or relation")),
    };
    for key in req
        .as_object()
        .ok_or_else(|| invalid("expected a graph record"))?
        .keys()
    {
        let allowed = match key.as_str() {
            "action" | "kind" | "id" | "properties" => true,
            "scope_id" | "source_channel" => create,
            "name" | "type" => kind == "entity",
            "source_id" | "target_id" | "relation_type" => create && kind == "relation",
            "source_content" | "skip_if_unchanged" => !create && kind == "entity",
            _ => false,
        };
        if !allowed {
            return Err(invalid(format!("unexpected graph field: {key}")));
        }
    }
    let properties = match req.get("properties") {
        None if create => "{}".to_owned(),
        Some(Value::Object(p))
            if !p.contains_key("tombstoned_at") && !RESERVED.iter().any(|&k| p.contains_key(k)) =>
        {
            encode(&req["properties"])?
        }
        _ => {
            return Err(invalid(
                "expected properties object without deletion or provenance fields",
            ))
        }
    };
    let scope_id = if req["scope_id"].is_null() {
        None
    } else {
        Some(field("scope_id")?)
    };
    let channel = match req.get("source_channel") {
        Some(_) => Some(field("source_channel")?),
        None => create.then(|| "legacy".to_owned()),
    };
    if channel.as_deref() == Some("work-slack") {
        return Err(invalid("isolated source channel"));
    }
    let content_hash = req
        .get("source_content")
        .map(|v| {
            v.as_str()
                .map(sha256)
                .ok_or_else(|| invalid("source_content must be text"))
        })
        .transpose()?;
    let skip_unchanged = match req.get("skip_if_unchanged") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err(invalid("skip_if_unchanged must be boolean")),
    };
    if skip_unchanged && content_hash.is_none() {
        return Err(invalid("skip_if_unchanged requires source_content"));
    }
    Ok(Record {
        id: field("id")?,
        create,
        fields,
        properties,
        stamp: now(),
        scope_id,
        channel,
        content_hash,
        skip_unchanged,
    })
}

impl Db<'_> {
    fn live(&self, id: &str, relation: bool) -> WriteResult<Value> {
        let sql = if relation {
            "SELECT source_id,target_id,scope_id FROM relations WHERE id=? AND source_channel IS NOT 'work-slack'
             AND NOT EXISTS(SELECT 1 FROM json_each(properties) WHERE key='tombstoned_at')"
        } else {
            "SELECT scope_id FROM entities WHERE id=? AND source_channel IS NOT 'work-slack'
             AND NOT EXISTS(SELECT 1 FROM json_each(properties) WHERE key='tombstoned_at')"
        };
        let row = self
            .one(sql, [id])?
            .ok_or_else(|| invalid("missing or hidden graph record"))?;
        self.validate_scope(row["scope_id"].as_str())?;
        Ok(row)
    }

    fn validate_record(&self, record: &Record) -> WriteResult<()> {
        self.validate_scope(record.scope_id.as_deref())?;
        let old;
        let (source, target, scope) = match &record.fields {
            Fields::Entity(..) => {
                if !record.create {
                    self.live(&record.id, false)?;
                }
                return Ok(());
            }
            Fields::Relation(a, b, _) => (a.as_str(), b.as_str(), record.scope_id.as_deref()),
            Fields::RelationUpdate => {
                old = self.live(&record.id, true)?;
                (
                    text(&old, "source_id")?,
                    text(&old, "target_id")?,
                    old["scope_id"].as_str(),
                )
            }
        };
        for id in [source, target] {
            if self.live(id, false)?["scope_id"].as_str() != scope {
                return Err(invalid("endpoint scope differs from relation"));
            }
        }
        Ok(())
    }
}

pub(crate) fn write(path: &Path, input: &Path) -> Result<Value> {
    let req = request(input)?;
    let record = record(&req)?;
    let conn = writer(path)?;
    let db = Db {
        conn: &conn,
        emit_delta: false,
    };
    let metadata = db.transaction(false, || {
        db.validate_record(&record)?;
        record.write(&db)
    })?;
    let mut result = json!({"id":req["id"], "kind":req["kind"], "status":"unchanged"});
    if let Some((_, version, scope, channel)) = metadata {
        result["status"] = json!(if req["action"] == "create" {
            "created"
        } else {
            "updated"
        });
        result["version"] = version.into();
        result["scope_id"] = scope.into();
        result["source_channel"] = channel.into();
    }
    Ok(result)
}

pub(crate) fn lifecycle(action: Lifecycle) -> Result<Value> {
    let (path, target) = match action {
        Lifecycle::Rebuild { db_path, wiki_root } => {
            let conn = writer(&db_path)?;
            return Db {
                conn: &conn,
                emit_delta: false,
            }
            .rebuild_wiki(&db_path, &wiki_root);
        }
        Lifecycle::Apply {
            db_path,
            request: input,
            wiki_root,
        } => {
            let req = request(&input)?;
            let canonical = encode(&req)?;
            let conn = writer(&db_path)?;
            let db = Db {
                conn: &conn,
                emit_delta: false,
            };
            let mut result = parse(&db.apply_request(&req, &canonical)?)?;
            if let Some(root) = wiki_root {
                match db.rebuild_wiki(&db_path, &root) {
                    Ok(wiki) => result["wiki"] = wiki,
                    Err(err) => {
                        result["graph_committed"] = true.into();
                        result["wiki_dirty"] = true.into();
                        result["wiki_error"] = err.to_string().into();
                    }
                }
            }
            return Ok(result);
        }
        Lifecycle::Status { db_path } => (db_path, None),
        Lifecycle::Inspect {
            db_path,
            target_kind,
            target_id,
        } => (db_path, Some((target_kind, target_id))),
    };
    let mut conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = conn.transaction()?;
    let db = Db {
        conn: &tx,
        emit_delta: false,
    };
    Ok(match target {
        Some((kind, id)) => db.inspect(&kind, &id)?,
        None => db.state()?,
    })
}

impl Db<'_> {
    fn inspect(&self, kind: &str, id: &str) -> WriteResult<Value> {
        let mut target = changes::target(self, kind, id)?;
        self.validate_scope(target["scope_id"].as_str())?;
        if target["source_channel"] == "work-slack" {
            return Err(invalid("isolated source channel"));
        }
        let mut result = self.state()?;
        result["target_kind"] = kind.into();
        result["target_id"] = id.into();
        result["scope_id"] = target["scope_id"].take();
        let mut evidence = if kind == "source" {
            result["source"] = self
                .one("SELECT * FROM lifecycle_sources WHERE source_id=?", [id])?
                .ok_or_else(|| invalid("unknown source_id"))?;
            let mut versions = self.all(
                "SELECT * FROM lifecycle_versions WHERE source_id=? ORDER BY revision",
                [id],
            )?;
            if result["source"]["kind"] == "local-code-project" {
                let mut previous: Option<(i64, [Value; 2])> = None;
                for version in &mut versions {
                    let mut token = parse(text(version, "token")?)?;
                    let rev = version["revision"]
                        .as_i64()
                        .ok_or_else(|| invalid("invalid project revision"))?;
                    if token["retired"].is_array() && token.get("source_version").is_none() {
                        if token.get("extractor_version").is_none() {
                            let pair = token.as_object_mut().unwrap().remove("versions");
                            let [extractor, ontology] = match pair {
                                Some(pair) => serde_json::from_value::<[String; 2]>(pair)
                                    .map_err(|_| invalid("invalid project version token"))?
                                    .map(Value::String),
                                None => {
                                    previous
                                        .filter(|(base, _)| Some(*base) == rev.checked_sub(1))
                                        .ok_or_else(|| invalid("missing project version base"))?
                                        .1
                                }
                            };
                            token["revision"] = version["revision"].clone();
                            token["extractor_version"] = extractor;
                            token["ontology_version"] = ontology;
                        }
                        token["source_version"] = token["content_hash"].clone();
                        version["token"] = encode(&token)?.into();
                    }
                    previous = Some((
                        rev,
                        [
                            token["extractor_version"].take(),
                            token["ontology_version"].take(),
                        ],
                    ));
                }
            }
            result["versions"] = versions.into();
            self.all("SELECT * FROM lifecycle_evidence WHERE source_id=?1 AND substr(source_id,-12)=substr(?1,-12)
                      ORDER BY revision,kind,target_id", [id])?
        } else {
            result["source"] = Value::Null;
            result["versions"] = Value::Array(Vec::new());
            self.all("SELECT * FROM lifecycle_evidence WHERE kind=? AND target_id=? ORDER BY source_id,revision", [kind,id])?
        };
        for row in &mut evidence {
            row["payload"] = parse(text(row, "payload")?)?;
        }
        let mut changes = self.all("SELECT * FROM lifecycle_changes WHERE target_kind=? AND target_id=? ORDER BY generation", [kind,id])?;
        for row in &mut changes {
            row["change"] = parse(text(row, "change_json")?)?;
        }
        result["evidence"] = evidence.into();
        result["changes"] = changes.into();
        Ok(result)
    }
}
