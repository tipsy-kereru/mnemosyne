//! Never expose a partial backup under the recovery filename.
use super::*;
use rusqlite::{
    backup::{Backup, StepResult},
    OpenFlags,
};
use std::path::Path;

pub(super) fn database_path(conn: &Connection) -> WriteResult<String> {
    let path: String = conn.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'",
        (),
        |row| row.get(0),
    )?;
    if path.is_empty() {
        return Err(invalid("backup requires a file-backed database"));
    }
    Ok(path)
}

pub(super) fn snapshot(source: &Connection, path: &str, label: &str) -> WriteResult<String> {
    let dir = Path::new(path)
        .parent()
        .ok_or_else(|| invalid("missing database directory"))?;
    let name = format!("{path}.{label}-{}.bak", uuid::Uuid::new_v4().simple());
    let stage = tempfile::Builder::new()
        .prefix(".mnemosyne-backup-")
        .tempfile_in(dir)?;
    {
        let mut dest =
            Connection::open_with_flags(stage.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // A single SQLite snapshot includes committed WAL pages, never a raw file copy.
        let result = Backup::new(source, &mut dest)?.step(-1)?;
        if !matches!(result, StepResult::Done) {
            return Err(invalid(
                "SQLite backup could not finish: database busy or locked",
            ));
        }
        let integrity: String = dest.query_row("PRAGMA integrity_check", (), |row| row.get(0))?;
        if integrity != "ok" {
            return Err(invalid(format!(
                "backup failed integrity check: {integrity}"
            )));
        }
        dest.close().map_err(|(_, err)| err)?;
    }
    stage.as_file().sync_all()?;
    let file = stage.persist_noclobber(&name).map_err(|e| e.error)?;
    #[cfg(windows)]
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(name)
}

pub(super) fn graph(conn: &Connection) -> WriteResult<String> {
    let tx = conn.unchecked_transaction()?;
    migration::require_graph(&tx)?;
    snapshot(&tx, &database_path(&tx)?, "backup")
}
