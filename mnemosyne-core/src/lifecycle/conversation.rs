//! Append-only chat sessions shared with Python's ChatStore.
use super::*;
use crate::Result;
use std::fmt::Write;
use uuid::Uuid;

const FIELDS: [&str; 3] = ["project", "scope_id", "source_channel"];
const NOT_FOUND: &str = "chat session not found";
const MAX_BYTES: usize = 16 * 1024;

pub(super) struct Session {
    id: Option<String>,
    scope: Value,
    // Only appends and retention tombstones can change a session's history.
    revision: (i64, i64),
    pub(super) context: String,
    pub(super) last_question: Option<String>,
}

pub(super) fn clean(text: &str) -> String {
    // Redact before truncating so a credential crossing the boundary cannot leak.
    let text = document::redact(text.into());
    if text.len() <= MAX_BYTES {
        return text.into_owned();
    }
    const MARKER: &str = "[truncated]";
    let mut end = MAX_BYTES - MARKER.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(MAX_BYTES);
    out.push_str(&text[..end]);
    out.push_str(MARKER);
    out
}

fn has_column(db: &Db, table: &str, name: &str) -> WriteResult<bool> {
    Ok(db
        .conn
        .prepare_cached("SELECT 1 FROM pragma_table_info(?) WHERE name=?")?
        .exists((table, name))?)
}

fn migrate(db: &Db) -> WriteResult<()> {
    db.batch(
        "CREATE TABLE IF NOT EXISTS chat_sessions (
        session_id TEXT PRIMARY KEY, project_hash TEXT, scope_id TEXT, created_at TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'active', source_channel TEXT);
        CREATE TABLE IF NOT EXISTS chat_turns (
        turn_id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES chat_sessions(session_id),
        role TEXT NOT NULL, content TEXT NOT NULL, citations TEXT, created_at TEXT NOT NULL,
        retention_purged_at TEXT);
        CREATE INDEX IF NOT EXISTS idx_chat_turns_session ON chat_turns(session_id);
        CREATE INDEX IF NOT EXISTS idx_chat_turns_created ON chat_turns(created_at);",
    )?;
    for (table, column) in [
        ("chat_sessions", "project_hash"),
        ("chat_sessions", "scope_id"),
        ("chat_sessions", "source_channel"),
        ("chat_turns", "retention_purged_at"),
    ] {
        if !has_column(db, table, column)? {
            db.batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
        }
    }
    Ok(())
}

fn stored_scope(db: &Db, id: &str) -> WriteResult<Value> {
    // Legacy sessions may lack any of the optional filter columns until save.
    let mut row = db
        .one(
            "SELECT * FROM chat_sessions WHERE session_id=? AND status='active'",
            [id],
        )?
        .ok_or_else(|| invalid(NOT_FOUND))?;
    Ok(
        json!({"project":row["project_hash"].take(),"scope_id":row["scope_id"].take(),"source_channel":row["source_channel"].take()}),
    )
}

fn validate(db: &Db, scope: &Value) -> WriteResult<()> {
    for field in FIELDS {
        if !scope[field].is_null() {
            text(scope, field)?;
        }
    }
    if scope["source_channel"]
        .as_str()
        .is_some_and(|s| db.isolated(s.trim()))
    {
        return Err(invalid("isolated channel cannot enter chat"));
    }
    db.validate_scope(scope["scope_id"].as_str())?;
    if let Some(project) = scope["project"].as_str() {
        if db
            .one(
                "SELECT source_channel FROM scopes WHERE name=? AND scope_type='project' LIMIT 1",
                [project],
            )?
            .is_some_and(|row| row["source_channel"] == "work-slack")
        {
            return Err(invalid("isolated project cannot enter chat"));
        }
    }
    Ok(())
}

fn revision(db: &Db, id: &str, retention: bool) -> WriteResult<(i64, i64)> {
    let sql = if retention {
        "SELECT count(*),count(retention_purged_at) FROM chat_turns WHERE session_id=?"
    } else {
        "SELECT count(*),0 FROM chat_turns WHERE session_id=?"
    };
    Ok(db
        .conn
        .query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?)))?)
}

pub(super) fn load(db: &Db, args: &mut Value) -> Result<Session> {
    let mut session = Session {
        id: None,
        scope: json!({}),
        revision: (0, 0),
        context: String::new(),
        last_question: None,
    };
    if args["session_id"].is_null() {
        for key in FIELDS {
            session.scope[key] = args[key].clone();
        }
        validate(db, &session.scope)?;
        return Ok(session);
    }
    let id = text(args, "session_id")?.to_owned();
    // The caller reads session state and retrieval evidence in the same snapshot.
    if !has_column(db, "chat_sessions", "session_id")? {
        return Err(NOT_FOUND.into());
    }
    session.scope = stored_scope(db, &id)?;
    for key in FIELDS {
        if !args[key].is_null() && args[key] != session.scope[key] {
            return Err(NOT_FOUND.into());
        }
    }
    validate(db, &session.scope)?;
    let retention = has_column(db, "chat_turns", "retention_purged_at")?;
    session.revision = revision(db, &id, retention)?;
    let limit = std::env::var("MNEMOSYNE_CHAT_CONTEXT_TURNS")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(10)
        .min(100);
    session.history(db, &id, limit, retention)?;
    for key in FIELDS {
        if !session.scope[key].is_null() {
            args[key] = session.scope[key].clone();
        }
    }
    session.id = Some(id);
    Ok(session)
}

impl Session {
    fn history(&mut self, db: &Db, id: &str, limit: i64, retention: bool) -> Result<()> {
        let omitted = self.revision.0 - limit;
        if omitted > 0 {
            write!(self.context, "[prior {omitted} turns summarized]")?;
        }
        let content = if retention {
            "CASE WHEN retention_purged_at IS NULL THEN content END"
        } else {
            "content"
        };
        // Include the prior question for follow-ups even with a one-turn prompt window.
        let mut stmt = db.conn.prepare(&format!(
            "SELECT role,{content} FROM chat_turns
            WHERE rowid IN (SELECT rowid FROM chat_turns WHERE session_id=?
            ORDER BY created_at DESC,rowid DESC LIMIT ?) ORDER BY created_at,rowid"
        ))?;
        let mut rows = stmt.query((id, limit.max(2)))?;
        let mut skip = limit == 1 && self.revision.0 > 1;
        while let Some(row) = rows.next()? {
            let outside = std::mem::take(&mut skip);
            let role = row.get_ref(0)?.as_str()?;
            let Some(raw) = row.get_ref(1)?.as_str_or_null()? else {
                continue;
            };
            if !matches!(role, "user" | "assistant") {
                continue;
            }
            let body = clean(raw);
            let content = body.trim();
            if content.is_empty() || content == "[retention-purged]" {
                continue;
            }
            if !outside {
                if !self.context.is_empty() {
                    self.context.push('\n');
                }
                write!(self.context, "{role}: ")?;
                self.context.extend(content.chars().map(|c| {
                    if matches!(c, '\r' | '\n') {
                        ' '
                    } else {
                        c
                    }
                }));
            }
            if role == "user" {
                self.last_question = Some(body);
            }
        }
        Ok(())
    }

    pub(super) fn save(self, db: &Db, question: &str, result: &mut Value) -> Result<()> {
        let question = clean(question);
        let answer = clean(result["answer"].as_str().ok_or("missing chat answer")?);
        let citations = match &result["citations"] {
            Value::Null => "[]".to_owned(),
            Value::Array(_) => encode(&result["citations"])?,
            _ => return Err("expected chat citations array".into()),
        };
        let new = self.id.is_none();
        let id = self.id.unwrap_or_else(|| random_id("sess"));
        let turn = random_id("turn");
        db.write_transaction(false, || {
            migrate(db)?;
            validate(db,&self.scope)?;
            if new {
                db.write_one("INSERT INTO chat_sessions(session_id,project_hash,scope_id,source_channel,created_at,status) VALUES(?,?,?,?,?,'active')",
                    (&id,self.scope["project"].as_str(),self.scope["scope_id"].as_str(),self.scope["source_channel"].as_str(),stamp()))?;
            } else if stored_scope(db,&id)? != self.scope || revision(db,&id,true)? != self.revision {
                return Err(invalid("chat history changed; retry the message"));
            }
            let insert = "INSERT INTO chat_turns(turn_id,session_id,role,content,citations,created_at) VALUES(?,?,?,?,?,?)";
            db.write_one(insert,(random_id("turn"),&id,"user",question,"[]",stamp()))?;
            db.write_one(insert,(&turn,&id,"assistant",answer,citations,stamp()))
        })?;
        result["session_id"] = id.into();
        result["turn_id"] = turn.into();
        Ok(())
    }
}

fn random_id(prefix: &str) -> String {
    // Keep 64 random bits, excluding UUID version and variant.
    let bits = Uuid::new_v4().as_u128();
    let suffix = ((bits >> 64) as u64 & 0xffff_ffff_ffff_0000) | (bits as u64 & 0xffff);
    format!("{prefix}_{suffix:016x}")
}

fn stamp() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_utf8_across_cap() {
        let secret = format!("ghp_{}", "x".repeat(36));
        let input = format!("{}{}끝", "가".repeat((MAX_BYTES - 12) / 3), secret);
        let capped = clean(&input);
        assert!(!capped.contains("ghp_"));
        assert!(capped.ends_with("[truncated]"));
        assert!(capped.len() <= MAX_BYTES);
        let multi = clean(&"가".repeat(MAX_BYTES));
        assert!(multi
            .trim_end_matches("[truncated]")
            .chars()
            .all(|c| c == '가'));
        assert!(multi.len() <= MAX_BYTES);
        assert_eq!(clean("plain eyJ"), "plain eyJ");
        assert_eq!(clean(&secret), "[REDACTED:github-token]");
    }

    #[test]
    fn scope_citations_and_stale_writer() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        migration::initialize(&conn)?;
        let db = Db::new(&conn);
        db.batch(
            "INSERT INTO scopes(id,name,scope_type,source_channel,created_at) VALUES
            ('s','local','project','cli',''), ('blocked','private','project','work-slack','')",
        )?;
        for mut args in [
            json!({"scope_id":"blocked"}),
            json!({"project":"private"}),
            json!({"source_channel":"work-slack"}),
        ] {
            assert!(load(&db, &mut args).is_err());
        }
        let mut args = json!({"project":"local","scope_id":"s","source_channel":"cli"});
        let mut result = json!({"answer":"Ada","citations":[{"type":"entity","id":"a"}]});
        load(&db, &mut args)?.save(&db, "Who?", &mut result)?;
        let row = db
            .one(
                "SELECT role,citations FROM chat_turns WHERE turn_id=?",
                [text(&result, "turn_id")?],
            )?
            .unwrap();
        assert_eq!(row["role"], "assistant");
        assert_eq!(parse(text(&row, "citations")?)?, result["citations"]);
        let mut resume = json!({"session_id":result["session_id"]});
        for key in FIELDS {
            let mut mismatch = resume.clone();
            mismatch[key] = "other".into();
            assert!(load(&db, &mut mismatch).is_err());
        }
        let first = load(&db, &mut resume)?;
        assert!(conn.is_autocommit());
        assert_eq!(first.last_question.as_deref(), Some("Who?"));
        for key in FIELDS {
            assert_eq!(args[key], resume[key]);
        }
        let stale = load(&db, &mut resume)?;
        first.save(&db, "Why?", &mut result)?;
        assert!(stale.save(&db, "Where?", &mut result).is_err());
        assert_eq!(
            db.one("SELECT count(*) AS n FROM chat_turns", ())?.unwrap()["n"],
            4
        );
        db.batch("UPDATE chat_sessions SET status='archived'")?;
        assert!(load(&db, &mut resume).is_err());
        Ok(())
    }

    #[test]
    fn legacy_redaction_migration_and_pair_rollback() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db::new(&conn);
        let mut args = json!({"session_id":"old"});
        assert!(load(&db, &mut args).is_err());
        db.batch("CREATE TABLE chat_sessions(session_id TEXT PRIMARY KEY,created_at TEXT,status TEXT);
            CREATE TABLE chat_turns(turn_id TEXT PRIMARY KEY,session_id TEXT,role TEXT,content TEXT,citations TEXT,created_at TEXT);
            INSERT INTO chat_sessions VALUES('old','','active');
            INSERT INTO chat_turns VALUES('1','old','user','past',NULL,''),
            ('2','old','user','TOKEN=secret',NULL,''),
            ('3','old','assistant','reply',NULL,'');
            CREATE TRIGGER fail_pair BEFORE INSERT ON chat_turns WHEN NEW.role='assistant'
            BEGIN SELECT RAISE(ABORT,'failed assistant'); END;")?;
        let mut session = load(&db, &mut args)?;
        assert!(!session.context.contains("secret"));
        session.context.clear();
        session.history(&db, "old", 2, false)?;
        assert_eq!(
            session.context,
            "[prior 1 turns summarized]\nuser: TOKEN=[REDACTED:value]\nassistant: reply"
        );
        assert!(!has_column(&db, "chat_turns", "retention_purged_at")?);
        let mut answer = json!({"answer":"OK","citations":[]});
        assert!(session.save(&db, "question", &mut answer).is_err());
        assert!(answer.get("turn_id").is_none());
        assert_eq!(revision(&db, "old", false)?.0, 3);
        db.batch("DROP TRIGGER fail_pair")?;
        load(&db, &mut args)?.save(&db, "question", &mut answer)?;
        let stale = load(&db, &mut args)?;
        db.batch("UPDATE chat_turns SET retention_purged_at='now' WHERE role='user'")?;
        assert!(stale.save(&db, "next", &mut answer).is_err());
        let purged = load(&db, &mut args)?;
        assert!(purged.last_question.is_none());
        assert!(!purged.context.contains("question"));
        Ok(())
    }
}
