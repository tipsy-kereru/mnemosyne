//! Additive graph migration. Never infer ownership of old rows or open the lifecycle gate.
use super::*;
use crate::graph_common::table_exists;
use rusqlite::OpenFlags;

pub(super) fn require_graph(conn: &Connection) -> WriteResult<()> {
    let app_id: i64 = conn.query_row("PRAGMA application_id", (), |row| row.get(0))?;
    if app_id != 0 || !table_exists(conn, "entities")? {
        return Err(invalid("expected an existing Mnemosyne knowledge graph"));
    }
    // Only recognized predecessor schemas qualify. In particular an arbitrary
    // SQLite table named entities is not permission to install graph triggers.
    for (table, columns) in [
        ("entities", "type,name,updated_at"),
        ("relations", "source_id,target_id,relation_type"),
    ] {
        if table == "relations" && !table_exists(conn, table)? {
            continue;
        }
        conn.prepare(&format!(
            "SELECT id,{columns},properties,created_at,version FROM main.{table} LIMIT 0"
        ))?;
        let primary: bool = conn.query_row(
            "SELECT count(*)=1 AND max(name='id' COLLATE NOCASE AND upper(type)='TEXT') \
             FROM pragma_table_info(?1) WHERE pk>0",
            [table],
            |r| r.get(0),
        )?;
        if !primary {
            return Err(invalid(format!("expected {table}.id TEXT PRIMARY KEY")));
        }
    }
    Ok(())
}

fn extend_rows(conn: &Connection, table: &str) -> WriteResult<()> {
    let mut columns =
        conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name=?2 COLLATE NOCASE")?;
    for (name, definition) in [
        ("scope_id", "TEXT DEFAULT NULL"),
        ("source_channel", "TEXT NOT NULL DEFAULT 'legacy'"),
        ("content_hash", "TEXT DEFAULT NULL"),
    ] {
        if table == "relations" && name == "content_hash" {
            continue;
        }
        if !columns.exists([table, name])? {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    Ok(())
}

pub(super) fn initialize(conn: &Connection) -> WriteResult<()> {
    conn.execute_batch(include_str!("graph.sql"))?;
    if conn.query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", (), |r| {
        r.get::<_, bool>(0)
    })? {
        let backfill = !table_exists(conn, "entity_fts")?;
        conn.execute_batch(include_str!("fts.sql"))?;
        if backfill {
            conn.execute("INSERT INTO entity_fts(rowid,name,type,properties) SELECT rowid,name,type,properties FROM entities", ())?;
        } else {
            conn.prepare("SELECT entity_fts,name,type,properties FROM entity_fts LIMIT 0")?;
        }
    }
    conn.execute_batch(include_str!("init.sql"))?;
    Ok(())
}

impl Db<'_> {
    fn require_current_graph(&self) -> WriteResult<()> {
        self.require_intact()?;
        for sql in [
            "SELECT scope_id,source_channel,content_hash FROM entities LIMIT 0",
            "SELECT scope_id,source_channel FROM relations LIMIT 0",
            "SELECT id,entity_id,type,name,properties,changed_at,change_type,version FROM entity_history LIMIT 0",
            "SELECT id,parent_id,scope_type,name,metadata,source_channel,created_at FROM scopes LIMIT 0",
            "SELECT project_hash,project_name,project_path,scope_id,domain,created_at,updated_at,metadata FROM projects LIMIT 0",
        ] {
            self.conn.prepare(sql)?;
        }
        Ok(())
    }

    pub(super) fn migrate_graph(&self) -> WriteResult<Option<String>> {
        self.write_transaction(true, || {
            let conn = self.conn;
            require_graph(conn)?;
            if table_exists(conn, "lifecycle_state")? {
                self.require_current_graph()?;
                projection::compact_indexes(self, true)?;
                return Ok(None);
            }
            if conn
                .prepare("SELECT 1 FROM sqlite_master WHERE name GLOB 'lifecycle_*'")?
                .exists(())?
            {
                return Err(invalid(
                    "partial lifecycle schema; restore a verified backup",
                ));
            }
            // SQLite cannot back up a connection in a write transaction. This
            // reserved writer blocks commits until the reader's snapshot and DDL agree.
            let path = backup::database_path(conn)?;
            let reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let backup = backup::snapshot(&reader, &path, "pre-lifecycle")?;
            drop(reader);
            extend_rows(conn, "entities")?;
            if table_exists(conn, "relations")? {
                extend_rows(conn, "relations")?;
            }
            initialize(conn)?;
            self.require_current_graph()?;
            Ok(Some(backup))
        })
    }
}
