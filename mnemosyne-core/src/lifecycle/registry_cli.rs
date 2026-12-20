//! Registry policy: canonical local paths, explicit writes and no isolated scope access.
use super::*;
use crate::{query, read_graph, resolved_name, Result};
use std::path::PathBuf;

#[cfg_attr(feature = "cli", derive(clap::Subcommand))]
pub enum Project {
    /// Register an existing directory, keyed by SHA-256 of its canonical path.
    Register {
        path: PathBuf,
        #[cfg_attr(feature = "cli", arg(long))]
        name: Option<String>,
        #[cfg_attr(feature = "cli", arg(long, default_value = "coding"))]
        domain: String,
        #[cfg_attr(feature = "cli", arg(long, default_value = "{}"))]
        metadata: String,
    },
    /// List registrations with direct visible entity counts.
    List,
    /// Look up a name or hash, defaulting to the current project.
    Show { identifier: Option<String> },
    /// Remove only the registration. The scope and graph rows remain.
    Unregister { identifier: String },
    /// Backfill registrations for unregistered scopes with visible entities.
    Migrate,
}

#[cfg_attr(feature = "cli", derive(clap::Subcommand))]
pub enum Scope {
    /// Create a project root, topic or nested session.
    Create {
        scope_type: String,
        name: String,
        #[cfg_attr(feature = "cli", arg(long))]
        parent_id: Option<String>,
        #[cfg_attr(feature = "cli", arg(long, default_value = "unknown"))]
        source_channel: String,
        #[cfg_attr(feature = "cli", arg(long, default_value = "{}"))]
        metadata: String,
    },
    Get {
        id: String,
    },
    Find {
        name: String,
        #[cfg_attr(feature = "cli", arg(long))]
        scope_type: Option<String>,
    },
    Ancestors {
        id: String,
    },
    Children {
        id: String,
    },
    Siblings {
        id: String,
    },
    Descendants {
        id: String,
    },
    /// Return visible IDs, including null for global.
    Visible {
        id: String,
    },
    /// Reassign records to global. Unregister projects first.
    Delete {
        id: String,
        #[cfg_attr(feature = "cli", arg(long))]
        cascade: bool,
    },
}

fn open(
    path: Option<PathBuf>,
    write: bool,
    work: impl FnOnce(Db<'_>) -> Result<Value>,
) -> Result<Value> {
    let run = |conn: &Connection| work(Db::new(conn));
    if write {
        let conn = native::writer(path.as_deref().ok_or("registry writes require --db-path")?)?;
        run(&conn)
    } else {
        read_graph(path, run)
    }
}

fn project_hash(db: &Db<'_>, id: &str) -> WriteResult<Option<String>> {
    let rows = db.all(
        "SELECT project_hash FROM projects WHERE project_hash=?1 OR project_name=?1 LIMIT 2",
        [id],
    )?;
    if rows.len() > 1 {
        return Err(invalid("ambiguous project identifier; use a unique hash"));
    }
    rows.first()
        .map(|row| text(row, "project_hash").map(str::to_owned))
        .transpose()
}

fn project_json(mut row: Value) -> Result<Value> {
    row["metadata"] = serde_json::from_str(row["metadata"].as_str().unwrap_or("{}"))?;
    Ok(row)
}

pub fn project(path: Option<PathBuf>, cmd: Project) -> Result<Value> {
    use Project::*;
    open(path, !matches!(cmd, List | Show { .. }), |db| match cmd {
        Register {
            path,
            name,
            domain,
            metadata,
        } => {
            let path = path.canonicalize()?;
            if !path.is_dir() {
                return Err("project path must be a directory".into());
            }
            let name = name
                .as_deref()
                .or_else(|| path.file_name()?.to_str())
                .ok_or("specify --name for a filesystem root")?;
            let path = resolved_name(&path)?;
            let scope = db.register_project(&sha256(&path), name, &path, &domain, &metadata)?;
            Ok(json!({"scope_id":scope}))
        }
        List => Ok(Value::Array(
            db.projects(None)?
                .into_iter()
                .map(project_json)
                .collect::<Result<_>>()?,
        )),
        Show { identifier } => {
            let hash = match identifier {
                Some(id) => project_hash(&db, &id)?,
                None => query::detected_hash()?,
            };
            let Some(hash) = hash else {
                return Ok(Value::Null);
            };
            db.projects(Some(&hash))?
                .pop()
                .map(project_json)
                .unwrap_or(Ok(Value::Null))
        }
        Unregister { identifier } => {
            let removed = db.transaction(false, || match project_hash(&db, &identifier)? {
                Some(hash) => db.unregister_project(&hash),
                None => Ok(false),
            })?;
            Ok(json!({"unregistered":removed}))
        }
        Migrate => Ok(json!({"migrated":db.migrate_projects()?})),
    })
}

fn scope_json(
    (id, kind, name, stamp, parent, metadata, channel): registry::ScopeRow,
) -> Result<Value> {
    let metadata: Value = serde_json::from_str(if metadata.is_empty() { "{}" } else { &metadata })?;
    Ok(
        json!({"id":id,"scope_type":kind,"name":name,"created_at":stamp,"parent_id":parent,
        "metadata":metadata,"source_channel":channel}),
    )
}

pub fn scope(path: Option<PathBuf>, cmd: Scope) -> Result<Value> {
    use Scope::*;
    open(path, matches!(cmd, Create { .. } | Delete { .. }), |db| {
        let (op, key, kind) = match cmd {
            Create {
                scope_type,
                name,
                parent_id,
                source_channel,
                metadata,
            } => {
                if db.isolated(&source_channel) {
                    return Err("isolated source channel".into());
                }
                return scope_json(db.transaction(false, || {
                    db.insert_scope(
                        &scope_type,
                        &name,
                        parent_id.as_deref(),
                        &source_channel,
                        &metadata,
                    )
                })?);
            }
            Delete { id, cascade } => return Ok(json!({"deleted":db.delete_scope(&id, cascade)?})),
            Get { id } => ("get", id, None),
            Find { name, scope_type } => ("find", name, scope_type),
            Ancestors { id } => ("ancestors", id, None),
            Children { id } => ("children", id, None),
            Siblings { id } => ("siblings", id, None),
            Descendants { id } => ("descendants", id, None),
            Visible { id } => return Ok(json!(db.visible_ids(&id)?)),
        };
        let single = matches!(op, "get" | "find");
        if !single
            && db
                .one(
                    "SELECT 1 FROM scopes WHERE id=? AND source_channel IS NOT 'work-slack'",
                    [&key],
                )?
                .is_none()
        {
            return Ok(json!([]));
        }
        let mut rows = db.scope_rows(op, &key, kind.as_deref(), true)?;
        if single {
            rows.pop().map(scope_json).unwrap_or(Ok(Value::Null))
        } else {
            Ok(Value::Array(
                rows.into_iter().map(scope_json).collect::<Result<_>>()?,
            ))
        }
    })
}
