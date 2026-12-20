//! Local graph services. Reads use a consistent snapshot; mutations require an explicit path.
use crate::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{env, path::PathBuf};

pub(crate) fn default_db() -> Result<PathBuf> {
    let home = env::home_dir().ok_or("no home directory; specify --db-path")?;
    let current = home.join("mnemosyne/graph/knowledge.db");
    let legacy = home.join("agent-memory/mnemosyne/graph/knowledge.db");
    Ok(if !current.try_exists()? && legacy.try_exists()? {
        legacy
    } else {
        current
    })
}

pub(crate) fn reader(db_path: Option<PathBuf>) -> Result<Connection> {
    let path = match db_path {
        Some(path) => path,
        None => default_db()?,
    };
    if !path.is_file() {
        return Err(format!("expected an existing graph database: {}", path.display()).into());
    }
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub(crate) fn read_graph(
    db_path: Option<PathBuf>,
    work: impl FnOnce(&Connection) -> Result<Value>,
) -> Result<Value> {
    let mut db = reader(db_path)?;
    // Scope resolution, traversal and stats must see the same commit.
    let tx = db.transaction()?;
    work(&tx)
}

pub fn query(
    db_path: Option<PathBuf>,
    expression: &str,
    project: Option<String>,
    detect_project: bool,
) -> Result<Value> {
    read_graph(db_path, |tx| {
        crate::query::execute(tx, expression, project, detect_project)
    })
}

pub fn stats(db_path: Option<PathBuf>) -> Result<Value> {
    read_graph(db_path, crate::query::stats)
}
