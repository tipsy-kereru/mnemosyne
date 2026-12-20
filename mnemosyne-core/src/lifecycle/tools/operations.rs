//! Local-only CLI operations. Neither inspection path opens a graph for writing.
use super::*;
use crate::{documents, graph_common::table_exists};
use chrono::{Datelike, Days};
use rusqlite::TransactionBehavior;
use std::{env, io, path::Path};

#[derive(clap::Subcommand)]
pub enum Retention {
    /// Count expired chat turns without changing the database.
    Status(RetentionOptions),
    /// Preview expired chat turns, or tombstone their content with --apply.
    Purge(RetentionOptions),
}

#[derive(clap::Args)]
pub struct RetentionOptions {
    #[arg(long)]
    pub db_path: Option<PathBuf>,
    /// Defaults to MNEMOSYNE_CHAT_RETENTION_DAYS, or 90.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    days: Option<u32>,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    /// Only effective for purge. Never deletes rows.
    #[arg(long)]
    apply: bool,
}

fn configured_days(raw: &str) -> Result<u32> {
    let raw = raw.trim();
    match raw.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        Err(e) if *e.kind() == std::num::IntErrorKind::PosOverflow => {
            Err("retention window is too large".into())
        }
        _ => {
            if !raw.is_empty() {
                eprintln!("Invalid MNEMOSYNE_CHAT_RETENTION_DAYS; using 90 days");
            }
            Ok(90)
        }
    }
}

pub fn retention(cmd: Retention) -> Result<Value> {
    let (options, apply) = match cmd {
        Retention::Status(o) => (o, false),
        Retention::Purge(o) => {
            let apply = o.apply && !o.dry_run;
            (o, apply)
        }
    };
    let days = match options.days {
        Some(days) => days,
        None => configured_days(&env::var("MNEMOSYNE_CHAT_RETENTION_DAYS").unwrap_or_default())?,
    };
    let mut graph = if apply {
        GraphTools::open(options.db_path)?
    } else {
        GraphTools::read_only(options.db_path)?
    };
    let tx = graph.0.transaction_with_behavior(if apply {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let report = purge(&tx, days, apply, Utc::now().naive_utc())?;
    tx.commit()?;
    Ok(report)
}

fn purge(conn: &Connection, days: u32, apply: bool, now: chrono::NaiveDateTime) -> Result<Value> {
    const ISO: &str = "%Y-%m-%dT%H:%M:%S%.6f";
    let cutoff = now
        .checked_sub_days(Days::new(days.into()))
        .filter(|dt| dt.year() > 0)
        .ok_or("retention window is too large")?
        .format(ISO)
        .to_string();
    let mut report = json!({"mode":if apply {"apply"} else {"dry-run"},"days":days,"cutoff":cutoff,"candidate_count":0,"sample_turn_ids":[]});
    if apply {
        report["purged_count"] = 0.into();
    }
    if !table_exists(conn, "chat_turns")? {
        return Ok(report);
    }
    let column = |table: &str, name: &str| {
        conn.prepare_cached("SELECT 1 FROM pragma_table_info(?) WHERE name=?")?
            .exists((table, name))
    };
    let mut predicate = String::from("created_at < ?1");
    let marked = column("chat_turns", "retention_purged_at")?;
    if marked {
        predicate.push_str(" AND retention_purged_at IS NULL");
    }
    // Legacy chat sessions may have neither channel nor scope metadata.
    if column("chat_sessions", "source_channel")? {
        predicate.push_str(" AND NOT EXISTS (SELECT 1 FROM chat_sessions s WHERE s.session_id=chat_turns.session_id AND s.source_channel='work-slack')");
    }
    if column("chat_sessions", "scope_id")? && column("scopes", "source_channel")? {
        predicate.push_str(" AND NOT EXISTS (SELECT 1 FROM chat_sessions s JOIN scopes c ON c.id=s.scope_id WHERE s.session_id=chat_turns.session_id AND c.source_channel='work-slack')");
    }
    let count: usize = conn.query_row(
        &format!("SELECT count(*) FROM chat_turns WHERE {predicate}"),
        [&cutoff],
        |r| r.get(0),
    )?;
    if count == 0 {
        return Ok(report);
    }
    report["candidate_count"] = count.into();
    let sample = conn
        .prepare(&format!(
            "SELECT turn_id FROM chat_turns WHERE {predicate} ORDER BY created_at,turn_id LIMIT 10"
        ))?
        .query_map([&cutoff], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    report["sample_turn_ids"] = sample.into();
    if apply {
        if !marked {
            conn.execute_batch("ALTER TABLE chat_turns ADD COLUMN retention_purged_at TEXT")?;
        }
        let changed = conn.execute(&format!("UPDATE chat_turns SET retention_purged_at=?2,content='[retention-purged]' WHERE {predicate}"), (&cutoff, now.format(ISO).to_string()))?;
        if changed != count {
            return Err("incomplete retention update".into());
        }
        report["purged_count"] = changed.into();
    }
    Ok(report)
}

#[derive(clap::Args)]
pub struct Obsidian {
    /// Local Obsidian vault to scan.
    vault: PathBuf,
    /// Ingest one file from the vault.
    #[arg(long, conflicts_with = "stats")]
    file: Option<PathBuf>,
    /// Personal graph outside the vault.
    #[arg(long)]
    db_path: PathBuf,
    /// Raw storage outside the vault.
    #[arg(long)]
    raw_root: PathBuf,
    /// Defaults to VAULT/_MnemosyneWiki.
    #[arg(long)]
    wiki_root: Option<PathBuf>,
    #[arg(long, default_value = "personal")]
    scope_id: String,
    #[arg(long, default_value = "obsidian")]
    source_channel: String,
    #[arg(long, default_value = "auto", value_parser = ["auto", "coding", "daily", "legal"])]
    domain: String,
    /// Additional vault-relative directories to skip.
    #[arg(long)]
    exclude_dir: Vec<PathBuf>,
    /// Forget cache keys for missing vault files only.
    #[arg(long)]
    prune: bool,
    /// Inspect hashes without extraction or writes.
    #[arg(long)]
    stats: bool,
    /// Preview local extraction without graph or wiki writes.
    #[arg(long)]
    dry_run: bool,
    /// Include bounded, redacted excerpts in generated wiki pages.
    #[arg(long)]
    wiki_excerpts: bool,
    #[arg(long)]
    pub quiet: bool,
}

const WIKI: &str = "_MnemosyneWiki";

// Canonicalize existing ancestors even for a not-yet-created output. Never follow
// symlinks or Windows junctions into a different storage or publication root.
fn local(path: &Path, base: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err("empty Obsidian path".into());
    }
    let path = match path.strip_prefix("~") {
        Ok(tail) => env::home_dir().ok_or("missing home directory")?.join(tail),
        Err(_) => base.join(path),
    };
    let mut path = std::path::absolute(path)?;
    let mut tail = Vec::new();
    for part in path.ancestors() {
        match part.symlink_metadata() {
            Ok(meta) if documents::is_link(&meta) && !documents::system_ancestor(part, &path) => {
                return Err(format!("unsafe linked path: {}", part.display()).into())
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tail.push(part.file_name().ok_or("invalid path")?.to_owned())
            }
            Err(e) => return Err(e.into()),
        }
    }
    for _ in &tail {
        path.pop();
    }
    let mut resolved = path.canonicalize()?;
    resolved.extend(tail.into_iter().rev());
    crate::resolved_name(&resolved)?;
    Ok(resolved)
}

pub fn obsidian(cmd: Obsidian) -> Result<Value> {
    let vault = local(&cmd.vault, Path::new(""))?;
    if !vault.is_dir() {
        return Err("vault root is not a directory".into());
    }
    let path = local(&cmd.db_path, Path::new(""))?;
    let raw = local(&cmd.raw_root, Path::new(""))?;
    if path.starts_with(&vault) {
        return Err("db-path must be outside the Obsidian vault".into());
    }
    if raw.starts_with(&vault) {
        return Err("raw-root must be outside the Obsidian vault".into());
    }
    let wiki = match cmd.wiki_root {
        Some(p) => local(&p, Path::new(""))?,
        None => local(Path::new(WIKI), &vault)?,
    };
    let mut exclude = vec![vault.join(".obsidian"), vault.join(".trash")];
    if vault.starts_with(&wiki)
        || path.starts_with(&wiki)
        || wiki.starts_with(&path)
        || raw.starts_with(&wiki)
        || wiki.starts_with(&raw)
        || exclude.iter().any(|p| wiki.starts_with(p))
        || (wiki.try_exists()? && !wiki.is_dir())
    {
        return Err("unsafe wiki-root: select a dedicated generated wiki directory".into());
    }
    exclude.push(vault.join(WIKI));
    exclude.push(wiki.clone());
    for item in &cmd.exclude_dir {
        if !item.as_os_str().is_empty() {
            exclude.push(local(item, &vault)?);
        }
    }
    let vault_id = sha256(&crate::resolved_name(&vault)?);
    let single = cmd.file.is_some();
    let target = if let Some(file) = cmd.file {
        let file = local(&file, Path::new(""))?;
        let relative = file
            .strip_prefix(&vault)
            .map_err(|_| "file must be inside the Obsidian vault")?;
        if !file.is_file() {
            return Err("expected a regular vault file".into());
        }
        if exclude.iter().any(|p| file.starts_with(p))
            || relative.iter().any(|name| documents::skip_name(name, true))
        {
            return Err("file is inside an excluded Obsidian directory".into());
        }
        file
    } else {
        vault
    };
    let scope = cmd.scope_id.trim();
    let channel = cmd.source_channel.trim();
    if scope.is_empty() || channel.is_empty() || channel == "work-slack" || scope == "work-slack" {
        return Err("invalid or isolated scope-id or source-channel".into());
    }
    let graph = if cmd.stats || cmd.dry_run {
        if path.try_exists()? {
            GraphTools::read_only(Some(path))?
        } else {
            let db = Connection::open_in_memory()?;
            migration::initialize(&db)?;
            GraphTools(db, None)
        }
    } else {
        GraphTools::open(Some(path))?
    };
    let args = json!({"path":target,"raw_root":raw,"wiki_root":wiki,"exclude":exclude,"obsidian_vault":vault_id,
        "scope_id":scope,"source_channel":channel,"domain":cmd.domain,"dry_run":cmd.dry_run,
        "stats":cmd.stats,"prune":cmd.prune && !single,"wiki_excerpts":cmd.wiki_excerpts});
    let mut result = graph.ingest("obsidian", args, None)?;
    let mut results = result["results"].take();
    if let Some(rows) = results.as_array_mut() {
        if cmd.stats {
            rows.clear();
        } else if !single {
            rows.retain(|r| r["skipped"] != true);
        }
        for row in rows.iter_mut() {
            row["errors"] = json!([]);
            if result["wiki"].is_null() {
                row["wiki_paths"] = json!([]);
            } else if single {
                row["wiki_paths"] = result["wiki"]
                    .as_object_mut()
                    .unwrap()
                    .remove("paths")
                    .unwrap();
            }
            if row.get("skip_reason").is_none() {
                row["skip_reason"] = Value::Null;
            }
        }
        for error in result["errors"].as_array_mut().into_iter().flatten() {
            rows.push(json!({"source":error["source"],"errors":[error["error"]]}));
        }
    }
    result["results"] = results;
    result["errors"] = result["files_failed"].clone();
    if single {
        result["changed"] = result["files_processed"].clone();
        result["new_files"] = 0.into();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn retention_previews_legacy_rows_without_migrating_and_preserves_audit() -> Result<()> {
        assert_eq!(configured_days(" 30 ")?, 30);
        for invalid in ["", "0", "-1", "bad"] {
            assert_eq!(configured_days(invalid)?, 90);
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("chat.db");
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE chat_turns(turn_id TEXT PRIMARY KEY,session_id TEXT,created_at TEXT,content TEXT,citations TEXT);
             CREATE TABLE chat_sessions(session_id TEXT PRIMARY KEY,scope_id TEXT,source_channel TEXT);
             CREATE TABLE scopes(id TEXT PRIMARY KEY,source_channel TEXT);
             INSERT INTO scopes VALUES ('private','work-slack');
             INSERT INTO chat_sessions VALUES ('ok',NULL,NULL),('channel',NULL,'work-slack'),('scoped','private','cli');
             INSERT INTO chat_turns VALUES
             ('a','ok','2000-01-01','old','[1]'),('b','ok','9999-01-01','future','[]'),
             ('c','channel','2000-01-01','private','[]'),('d','scoped','2000-01-01','private','[]');"
        )?;
        let opts = || RetentionOptions {
            db_path: Some(path.clone()),
            days: Some(30),
            dry_run: false,
            apply: true,
        };
        let preview = retention(Retention::Status(opts()))?;
        assert_eq!(preview["sample_turn_ids"], json!(["a"]));
        assert_eq!(preview["mode"], "dry-run");
        assert!(preview.get("purged_count").is_none());
        assert!(!db
            .prepare(
                "SELECT 1 FROM pragma_table_info('chat_turns') WHERE name='retention_purged_at'"
            )?
            .exists(())?);
        let applied = retention(Retention::Purge(opts()))?;
        assert_eq!(applied["purged_count"], 1);
        assert_eq!(retention(Retention::Purge(opts()))?["purged_count"], 0);
        let rows = Db::new(&db).all(
            "SELECT content,citations,retention_purged_at FROM chat_turns ORDER BY turn_id",
            (),
        )?;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["content"], "[retention-purged]");
        assert_eq!(rows[0]["citations"], "[1]");
        assert!(rows[0]["retention_purged_at"].is_string());
        assert_eq!(rows[1]["content"], "future");
        assert_eq!(rows[2]["content"], "private");
        assert_eq!(rows[3]["content"], "private");
        Ok(())
    }

    #[test]
    fn cutoff_is_strict_and_sample_is_bounded() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE chat_turns(turn_id TEXT PRIMARY KEY,content TEXT,created_at TEXT,retention_purged_at TEXT);
             INSERT INTO chat_turns VALUES ('edge','keep','2025-01-01T00:00:00.000000',NULL),('marked','keep','2001','2002');"
        )?;
        for day in 1..=12 {
            db.execute(
                "INSERT INTO chat_turns VALUES (?,'old',?,NULL)",
                (day.to_string(), format!("2024-12-{day:02}")),
            )?;
        }
        let now = chrono::NaiveDate::from_ymd_opt(2025, 1, 2)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let preview = purge(&db, 1, false, now)?;
        assert_eq!(preview["candidate_count"], 12);
        assert_eq!(
            preview["sample_turn_ids"],
            json!(["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"])
        );
        Ok(())
    }

    fn options(root: &Path) -> Obsidian {
        Obsidian {
            vault: root.join("vault"),
            file: None,
            db_path: root.join("graph.db"),
            raw_root: root.join("raw"),
            wiki_root: None,
            scope_id: "personal".into(),
            source_channel: "obsidian".into(),
            domain: "auto".into(),
            exclude_dir: vec!["private".into()],
            prune: false,
            stats: false,
            dry_run: false,
            wiki_excerpts: false,
            quiet: false,
        }
    }

    #[test]
    fn vault_preview_excludes_metadata_and_rejects_unsafe_paths() -> Result<()> {
        let dir = tempfile::Builder::new().prefix("vault-").tempdir()?;
        let opts = || options(dir.path());
        let vault = opts().vault;
        for sub in [".obsidian", ".trash", WIKI, "custom", "private", "notes"] {
            fs::create_dir_all(vault.join(sub))?;
            fs::write(vault.join(sub).join("note.md"), "# Entry")?;
        }
        let custom = vault.join("custom");
        let stats = obsidian(Obsidian {
            stats: true,
            wiki_root: Some(custom.clone()),
            ..opts()
        })?;
        assert_eq!(stats["new_files"], 1);
        assert_eq!(stats["results"], json!([]));
        assert!(obsidian(Obsidian {
            dry_run: true,
            file: Some(custom.join("note.md")),
            wiki_root: Some(custom),
            ..opts()
        })
        .is_err());
        assert!(obsidian(Obsidian {
            dry_run: true,
            file: Some(vault.join("../other.md")),
            ..opts()
        })
        .is_err());
        assert!(obsidian(Obsidian {
            dry_run: true,
            db_path: vault.join("data/graph.db"),
            ..opts()
        })
        .is_err());
        assert!(obsidian(Obsidian {
            dry_run: true,
            raw_root: vault.join("raw"),
            ..opts()
        })
        .is_err());
        assert!(obsidian(Obsidian {
            dry_run: true,
            wiki_root: Some(vault.clone()),
            ..opts()
        })
        .is_err());
        assert!(obsidian(Obsidian {
            dry_run: true,
            source_channel: " work-slack ".into(),
            ..opts()
        })
        .is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path(), vault.join("linked"))?;
            assert!(obsidian(Obsidian {
                dry_run: true,
                wiki_root: Some(vault.join("linked/wiki")),
                ..opts()
            })
            .is_err());
        }
        assert!(!opts().db_path.exists());
        assert!(!opts().raw_root.exists());
        Ok(())
    }

    #[test]
    fn vault_domains_incremental_cache_and_wiki_stay_local() -> Result<()> {
        let dir = tempfile::Builder::new().prefix("vault-").tempdir()?;
        let opts = || options(dir.path());
        let vault = opts().vault;
        let note = vault.join("legal/agreement.md");
        fs::create_dir_all(note.parent().unwrap())?;
        fs::write(&note, "# Agreement\nParty shall deliver goods")?;
        native::init(&opts().db_path)?;
        let db = native::writer(&opts().db_path)?;
        db.execute_batch(
            "INSERT INTO scopes(id,scope_type,name,source_channel,created_at) VALUES('blocked','project','blocked','work-slack','');
             INSERT INTO entities(id,type,name,created_at,updated_at,source_channel) VALUES('foreign','note','OutsideVault','','','cli');"
        )?;
        assert!(obsidian(Obsidian {
            scope_id: "blocked".into(),
            ..opts()
        })
        .is_err());
        assert_eq!(
            obsidian(Obsidian {
                dry_run: true,
                ..opts()
            })?["new_files"],
            1
        );
        assert!(!vault.join(WIKI).exists());
        assert!(!table_exists(&db, "ingest_cache")?);
        let report = obsidian(Obsidian {
            file: Some(note.clone()),
            ..opts()
        })?;
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["changed"], 1);
        assert!(db.prepare("SELECT 1 FROM entities WHERE type='obligation' AND scope_id='personal' AND source_channel='obsidian'")?.exists(())?);
        let wiki = fs::read_to_string(vault.join(WIKI).join("index.md"))?;
        assert!(wiki.contains("Agreement"));
        assert!(!wiki.contains("OutsideVault"));
        let again = obsidian(opts())?;
        assert_eq!(again["unchanged"], 1);
        assert_eq!(again["results"], json!([]));
        let second = dir.path().join("other");
        fs::create_dir(&second)?;
        fs::write(second.join("note.md"), "# Different")?;
        obsidian(Obsidian {
            vault: second.clone(),
            ..opts()
        })?;
        assert!(!fs::read_to_string(second.join(WIKI).join("index.md"))?.contains("Agreement"));
        fs::remove_file(&note)?;
        assert_eq!(
            obsidian(Obsidian {
                prune: true,
                ..opts()
            })?["pruned"],
            1
        );
        assert_eq!(
            obsidian(Obsidian {
                vault: second,
                stats: true,
                ..opts()
            })?["unchanged"],
            1
        );
        assert!(db
            .prepare("SELECT 1 FROM entities WHERE type='obligation'")?
            .exists(())?);
        Ok(())
    }
}
