//! Graph migration. Never infer ownership of old rows or open the lifecycle gate.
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
    conn.execute_batch(include_str!("history.sql"))?;
    Ok(())
}

// The reserved writer blocks commits while a separate handle backs up the last
// committed snapshot. SQLite cannot back up the writer itself in a transaction.
fn before_migration(conn: &Connection, label: &str) -> WriteResult<String> {
    let path = backup::database_path(conn)?;
    let reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    backup::snapshot(&reader, &path, label)
}

// Rebuild only the stock layout, and only during an explicit migration. Renaming
// a table also retargets views, foreign keys and triggers, including TEMP triggers.
fn rekey_history(db: &Db<'_>) -> WriteResult<Option<String>> {
    let conn = db.conn;
    if !conn
        .prepare("SELECT 1 FROM sqlite_master WHERE name='sqlite_autoindex_lifecycle_evidence_1'")?
        .exists(())?
    {
        return Ok(None);
    }
    let mut objects = conn.prepare(
        "SELECT sql FROM sqlite_master
         WHERE instr(lower(sql),'lifecycle_evidence') OR instr(lower(sql),'lifecycle_jobs')
         UNION ALL SELECT '' FROM sqlite_temp_master
         WHERE instr(lower(sql),'lifecycle_evidence') OR instr(lower(sql),'lifecycle_jobs')",
    )?;
    let mut required = 0;
    let mut source_index = false;
    let mut revision = None;
    let mut retire = false;
    for sql in objects.query_map((), |row| row.get::<_, String>(0))? {
        let sql = sql?;
        let matches = |s: &str| sql.split_whitespace().eq(s.split_whitespace());
        if matches(
            "CREATE TABLE lifecycle_jobs (
            job_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, result TEXT NOT NULL,
            completed_at TEXT NOT NULL) WITHOUT ROWID",
        ) || matches(
            "CREATE TABLE lifecycle_evidence (
                source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
                target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL,
                PRIMARY KEY(source_id,revision,kind,target_id))",
        ) || matches(
            "CREATE INDEX lifecycle_evidence_active ON
                lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1",
        ) {
            required += 1;
        } else if matches(
            "CREATE INDEX lifecycle_active_source ON
            lifecycle_evidence(substr(source_id,-12)) WHERE active=1",
        ) {
            source_index = true;
        } else if matches(
            "CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision
            ON lifecycle_sources BEGIN INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence WHERE source_id=NEW.source_id
            AND revision IN (OLD.applied_revision,NEW.applied_revision); END",
        ) {
            revision = Some(false);
        } else if matches(
            "CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision
            ON lifecycle_sources BEGIN INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence WHERE source_id=NEW.source_id
            AND revision=NEW.applied_revision; END",
        ) {
            revision = Some(true);
        } else if matches(
            "CREATE TRIGGER lifecycle_project_retire AFTER UPDATE OF active
            ON lifecycle_evidence WHEN OLD.active=1 AND NEW.active=0 BEGIN INSERT OR IGNORE INTO
            lifecycle_projection_dirty VALUES (OLD.kind,OLD.target_id); END",
        ) {
            retire = true;
        } else {
            return Ok(None);
        }
    }
    if required != 3 || source_index != revision.is_some() || retire != revision.unwrap_or(false) {
        return Ok(None);
    }
    let backup = before_migration(conn, "pre-history")?;
    if source_index {
        db.batch(
            "DROP TRIGGER main.lifecycle_project_revision; DROP INDEX main.lifecycle_active_source",
        )?;
    }
    db.batch(
        "DROP INDEX main.lifecycle_evidence_active;
         ALTER TABLE main.lifecycle_evidence RENAME TO lifecycle_old_evidence;
         ALTER TABLE main.lifecycle_jobs RENAME TO lifecycle_old_jobs;",
    )?;
    db.batch(include_str!("history.sql"))?;
    db.batch(
        "INSERT INTO main.lifecycle_jobs
             SELECT job_id,request_digest,result,completed_at,length(job_id)
             FROM main.lifecycle_old_jobs ORDER BY length(job_id),job_id;
         INSERT INTO main.lifecycle_evidence(rowid,source_id,revision,kind,target_id,payload,active)
             SELECT rowid,* FROM main.lifecycle_old_evidence ORDER BY rowid;
         DROP TABLE main.lifecycle_old_jobs;
         DROP TABLE main.lifecycle_old_evidence;",
    )?;
    if source_index {
        db.batch("CREATE INDEX main.lifecycle_active_source ON lifecycle_evidence(substr(source_id,-12)) WHERE active=1")?;
        projection::install_retirements(db)?;
    }
    db.require_intact()?;
    Ok(Some(backup))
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
                return rekey_history(self);
            }
            if conn
                .prepare("SELECT 1 FROM sqlite_master WHERE name GLOB 'lifecycle_*'")?
                .exists(())?
            {
                return Err(invalid(
                    "partial lifecycle schema; restore a verified backup",
                ));
            }
            let backup = before_migration(conn, "pre-lifecycle")?;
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
