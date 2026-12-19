//! Graph migration. Never infer ownership of old rows or open the lifecycle gate.
use super::*;
use crate::graph_common::table_exists;
use rusqlite::{OpenFlags, OptionalExtension};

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

// Keep target order for streaming projection; the source tail only locates candidates.
const EVIDENCE_KEY: &str = "CREATE INDEX lifecycle_evidence_key ON lifecycle_evidence(substr(source_id,-12),revision,kind,target_id)";

const JOBS: &str = include_str!("jobs.sql");

// v0.16.0 declared id_size last, which SQLite 3.40 reports as NULL values.
const JOBS_ID_LAST: &str = "CREATE TABLE lifecycle_jobs (
    job_id TEXT NOT NULL, request_digest TEXT NOT NULL, result TEXT NOT NULL,
    completed_at TEXT NOT NULL, id_size INTEGER NOT NULL CHECK(id_size=length(job_id)),
    PRIMARY KEY(id_size,job_id)) WITHOUT ROWID";

// Rebuild the table in the caller's transaction, so a failure leaves it untouched.
// A database with anything else attached to the table keeps working as it is:
// reads and writes name their columns.
fn reorder_jobs(db: &Db<'_>) -> WriteResult<()> {
    let conn = db.conn;
    let shape: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='lifecycle_jobs'",
            (),
            |r| r.get(0),
        )
        .optional()?;
    if !shape.is_some_and(|sql| sql.split_whitespace().eq(JOBS_ID_LAST.split_whitespace())) {
        return Ok(());
    }
    let attached: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name!='lifecycle_jobs'
            AND instr(lower(sql),'lifecycle_jobs'))
         OR EXISTS(SELECT 1 FROM sqlite_temp_master WHERE instr(lower(sql),'lifecycle_jobs'))",
        (),
        |r| r.get(0),
    )?;
    if attached {
        return Ok(());
    }
    let columns = "id_size,job_id,request_digest,result,completed_at";
    db.batch("ALTER TABLE main.lifecycle_jobs RENAME TO lifecycle_jobs_v16")?;
    db.batch(JOBS)?;
    db.batch(&format!(
        "INSERT INTO main.lifecycle_jobs({columns})
         SELECT {columns} FROM main.lifecycle_jobs_v16 ORDER BY id_size,job_id"
    ))?;
    let same: bool = conn.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM main.lifecycle_jobs_v16)=(SELECT count(*) FROM main.lifecycle_jobs)
             AND NOT EXISTS(SELECT {columns} FROM main.lifecycle_jobs_v16
                            EXCEPT SELECT {columns} FROM main.lifecycle_jobs)"
        ),
        (),
        |r| r.get(0),
    )?;
    if !same {
        return Err(invalid("incomplete lifecycle jobs migration"));
    }
    db.batch("DROP TABLE main.lifecycle_jobs_v16")
}

// Older indexes include line numbers. The index is derived, so replace it whole.
fn upgrade_fts(conn: &Connection) -> WriteResult<()> {
    if !conn.query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", (), |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(());
    }
    let existing = table_exists(conn, "entity_fts")?;
    let current: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE
         (type='table' AND name='entity_fts' AND instr(sql,'entity_fts_content'))
         OR (type='view' AND name='entity_fts_content')
         OR (type='trigger' AND name IN ('entity_ai','entity_ad','entity_au')
             AND tbl_name='entities' AND instr(sql,'$.evidence[3].locator'' ELSE'))",
        (),
        |r| r.get(0),
    )?;
    if existing && current == 5 {
        conn.prepare("SELECT entity_fts,name,type,properties FROM entity_fts LIMIT 0")?;
        return Ok(());
    }
    // Keep page size and merge settings, such as the packed 1984-byte pages.
    let config: Vec<(String, rusqlite::types::Value)> = if table_exists(conn, "entity_fts_config")?
    {
        conn.prepare("SELECT k,v FROM entity_fts_config WHERE k!='version'")?
            .query_map((), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    } else {
        Vec::new()
    };
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS entity_ai; DROP TRIGGER IF EXISTS entity_ad;
         DROP TRIGGER IF EXISTS entity_au; DROP TABLE IF EXISTS entity_fts;
         DROP VIEW IF EXISTS entity_fts_content;",
    )?;
    conn.execute_batch(include_str!("fts.sql"))?;
    for (key, value) in config {
        conn.execute(
            "INSERT INTO entity_fts(entity_fts,rank) VALUES(?,?)",
            (key, value),
        )?;
    }
    conn.execute("INSERT INTO entity_fts(entity_fts) VALUES('rebuild')", ())?;
    Ok(())
}

pub(super) fn initialize(conn: &Connection) -> WriteResult<()> {
    conn.execute_batch(include_str!("graph.sql"))?;
    upgrade_fts(conn)?;
    conn.execute_batch(include_str!("init.sql"))?;
    conn.execute_batch(JOBS)?;
    conn.execute_batch(include_str!("history.sql"))?;
    conn.execute_batch(EVIDENCE_KEY)?;
    conn.execute_batch(include_str!("history_guards.sql"))?;
    Ok(())
}

// The reserved writer blocks commits while a separate handle backs up the last
// committed snapshot. SQLite cannot back up the writer itself in a transaction.
fn before_migration(conn: &Connection, label: &str) -> WriteResult<String> {
    let path = backup::database_path(conn)?;
    let reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    backup::snapshot(&reader, &path, label)
}

// Bind borrowed SQLite values one row at a time, including sparse evidence rowids.
fn copy_history(source: &Connection, target: &Connection) -> WriteResult<()> {
    for (select, insert) in [
        (
            "SELECT job_id,request_digest,result,completed_at FROM main.lifecycle_jobs
             ORDER BY length(job_id),job_id",
            "INSERT INTO main.lifecycle_jobs(job_id,request_digest,result,completed_at,id_size)
             VALUES (?,?,?,?,length(?1))",
        ),
        (
            "SELECT rowid,source_id,revision,kind,target_id,payload,active
             FROM main.lifecycle_evidence ORDER BY rowid",
            "INSERT INTO main.lifecycle_evidence(rowid,source_id,revision,kind,target_id,payload,active)
             VALUES (?,?,?,?,?,?,?)",
        ),
    ] {
        let mut read = source.prepare(select)?;
        let mut write = target.prepare(insert)?;
        let columns = read.column_count();
        let mut rows = read.query(())?;
        while let Some(row) = rows.next()? {
            for i in 0..columns {
                let value = rusqlite::types::ToSqlOutput::Borrowed(row.get_ref(i)?);
                write.raw_bind_parameter(i + 1, value)?;
            }
            if write.raw_execute()? != 1 {
                return Err(invalid("incomplete lifecycle history migration"));
            }
        }
    }
    Ok(())
}

fn has_legacy_key(conn: &Connection) -> WriteResult<bool> {
    Ok(conn
        .prepare("SELECT 1 FROM sqlite_master WHERE name='sqlite_autoindex_lifecycle_evidence_1'")?
        .exists(())?)
}

// SQLite chooses statement-journal storage at BEGIN. Only override the default
// for small databases, and never reset an existing TEMP schema (it would be lost).
fn memory_sort(conn: &Connection) -> WriteResult<bool> {
    if !conn.is_autocommit() || !has_legacy_key(conn)? {
        return Ok(false);
    }
    let mut databases = 0;
    conn.pragma_query(None, "database_list", |_| {
        databases += 1;
        Ok(())
    })?;
    if databases != 1 || conn.query_row("PRAGMA temp_store", (), |r| r.get::<_, i64>(0))? != 0 {
        return Ok(false);
    }
    let pages: i64 = conn.query_row("PRAGMA main.page_count", (), |r| r.get(0))?;
    let size: i64 = conn.query_row("PRAGMA main.page_size", (), |r| r.get(0))?;
    Ok(pages * size <= 32 * 1024 * 1024)
}

// Recheck under the writer lock, including dependencies on both schemas.
fn rekey_history(db: &Db<'_>) -> WriteResult<Option<String>> {
    let conn = db.conn;
    if !has_legacy_key(conn)? {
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
        if projection::OLD_TARGETS.contains(&sql.as_str())
            || matches(
                "CREATE TABLE lifecycle_jobs (
            job_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, result TEXT NOT NULL,
            completed_at TEXT NOT NULL) WITHOUT ROWID",
            )
            // v0.14.0 through v0.15.1 created an ordinary rowid table.
            || matches(
                "CREATE TABLE lifecycle_jobs (
            job_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, result TEXT NOT NULL,
            completed_at TEXT NOT NULL)",
            )
            || matches(
                "CREATE TABLE lifecycle_evidence (
                source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
                target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL,
                PRIMARY KEY(source_id,revision,kind,target_id))",
            )
            || matches(
                "CREATE INDEX lifecycle_evidence_active ON
                lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1",
            )
        {
            required += 1;
        } else if sql == projection::OLD_SOURCE
            || matches(
                "CREATE INDEX lifecycle_active_source ON
            lifecycle_evidence(substr(source_id,-12)) WHERE active=1",
            )
        {
            source_index = true;
        } else if matches(
            "CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision
            ON lifecycle_sources BEGIN INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence WHERE source_id=NEW.source_id
            AND revision IN (OLD.applied_revision,NEW.applied_revision); END",
        ) || matches(
            "CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision
            ON lifecycle_sources BEGIN INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence WHERE source_id=NEW.source_id
            AND substr(source_id,-12)=substr(NEW.source_id,-12)
            AND revision IN (OLD.applied_revision,NEW.applied_revision); END",
        ) {
            revision = Some(false);
        } else if matches(
            "CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision
            ON lifecycle_sources BEGIN INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence WHERE source_id=NEW.source_id
            AND revision=NEW.applied_revision; END",
        ) || matches(
            "CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision
            ON lifecycle_sources BEGIN INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence WHERE source_id=NEW.source_id
            AND substr(source_id,-12)=substr(NEW.source_id,-12)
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
    let reader = Connection::open_with_flags(&backup, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let snapshot = reader.unchecked_transaction()?;
    // A disk-backed sort and statement journal cost more than the packed key saves.
    let pack_key = conn.query_row("PRAGMA temp_store", (), |r| r.get::<_, i64>(0))? == 2;
    if source_index {
        db.batch("DROP TRIGGER main.lifecycle_project_revision")?;
    }
    // Reuse the old pages now, rather than leaving both trees' worth of space
    // in the main file and rewriting freelist trunks on subsequent saves.
    db.batch("DROP TABLE main.lifecycle_evidence; DROP TABLE main.lifecycle_jobs;")?;
    db.batch(JOBS)?;
    db.batch(include_str!("history.sql"))?;
    if !pack_key {
        db.batch(EVIDENCE_KEY)?;
    }
    // The verified predecessor enforces uniqueness until the guards are installed.
    copy_history(&snapshot, conn)?;
    if pack_key {
        db.batch(EVIDENCE_KEY)?;
    }
    db.batch(include_str!("history_guards.sql"))?;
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
        let memory = memory_sort(self.conn)?;
        if memory {
            self.batch("PRAGMA temp_store=MEMORY")?;
        }
        let result = self.write_transaction(true, || {
            let conn = self.conn;
            require_graph(conn)?;
            if table_exists(conn, "lifecycle_state")? {
                self.require_current_graph()?;
                // A history rebuild replaces both evidence indexes itself.
                let backup = rekey_history(self)?;
                reorder_jobs(self)?;
                projection::compact_indexes(self, true)?;
                upgrade_fts(conn)?;
                return Ok(backup);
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
        });
        if memory {
            self.batch("PRAGMA temp_store=DEFAULT")?;
        }
        result
    }
}
