//! Editable legacy pages. A graph with lifecycle generations has exactly one current index.
use super::*;
use crate::graph_common::{table_exists, VISIBLE_ENTITY, VISIBLE_RELATIONS};
use crate::Result;
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};
use uuid::Uuid;

mod audit;
mod conflicts;
mod render;
mod semantic;
#[cfg(test)]
mod tests;

const START: &str = "<!-- MNEMOSYNE:GENERATED:START -->";
const END: &str = "<!-- MNEMOSYNE:GENERATED:END -->";

fn expand(path: &Path) -> Result<PathBuf> {
    Ok(match path.strip_prefix("~") {
        Ok(tail) => std::env::home_dir()
            .ok_or("no home directory for wiki root")?
            .join(tail),
        Err(_) => path.to_owned(),
    })
}

// DB and frontmatter source paths are metadata, not authority to fetch URLs or read excerpts.
fn local_path(name: &str) -> Result<Option<PathBuf>> {
    if name.is_empty()
        || name.contains("://")
        || name.starts_with(['/', '\\']) && name[1..].starts_with(['/', '\\'])
    {
        return Ok(None);
    }
    Ok(Some(expand(Path::new(name))?))
}

fn check_path(path: &Path) -> Result<()> {
    for part in path.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
        let meta = match fs::symlink_metadata(part) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        #[cfg(windows)]
        let linked = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
        #[cfg(not(windows))]
        let linked = meta.is_symlink();
        if linked || !(meta.is_file() || meta.is_dir()) {
            return Err(format!("unsafe wiki path: {}", part.display()).into());
        }
    }
    Ok(())
}

fn read_page(path: &Path) -> Result<Option<String>> {
    check_path(path)?;
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

struct Lock {
    path: PathBuf,
    owner: String,
}
impl Lock {
    fn acquire(root: &Path, action: &str, args: &Value) -> Result<Self> {
        let timeout = match args.get("lock_timeout") {
            None => 10.,
            Some(v) => v
                .as_f64()
                .filter(|s| s.is_finite() && *s >= 0.)
                .ok_or("invalid lock_timeout")?,
        };
        let path =
            if let Some(dir) = std::env::var_os("MNEMOSYNE_LOCK_DIR").filter(|s| !s.is_empty()) {
                let dir = expand(Path::new(&dir))?;
                check_path(&dir)?;
                fs::create_dir_all(&dir)?;
                let id = Uuid::new_v5(
                    &Uuid::NAMESPACE_DNS,
                    root.to_str().ok_or("wiki path not UTF-8")?.as_bytes(),
                )
                .simple()
                .to_string();
                dir.join(format!(".mnemosyne-wiki-{}.lock", &id[..12]))
            } else {
                root.join(".mnemosyne-wiki.lock")
            };
        fs::create_dir_all(root)?;
        check_path(&path)?;
        let owner = Uuid::new_v4().simple().to_string();
        let started = Instant::now();
        let mut file = loop {
            match File::create_new(&path) {
                Ok(file) => break file,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if started.elapsed().as_secs_f64() >= timeout {
                        return Err(format!(
                            "wiki locked: {} (timeout: {timeout}s)",
                            path.display()
                        )
                        .into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e.into()),
            }
        };
        let metadata = json!({"owner_token":owner,"pid":std::process::id(),"action":action,"wiki_root":root,"created_at":now(),
            "hostname":std::env::var("COMPUTERNAME").or_else(|_|std::env::var("HOSTNAME")).unwrap_or_default()});
        if let Err(e) = writeln!(file, "{metadata}") {
            drop(file);
            fs::remove_file(path)?;
            return Err(e.into());
        }
        Ok(Self { path, owner })
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        if let Ok(Some(raw)) = read_page(&self.path) {
            if parse(&raw).is_ok_and(|v| v["owner_token"] == self.owner) {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

fn short_hash(s: &str) -> String {
    // Existing source, collision, conflict and tombstone names use this exact prefix.
    sha1_smol::Sha1::from(s.as_bytes()).digest().to_string()[..10].to_owned()
}
fn field<'a>(v: &'a Value, key: &str, default: &'a str) -> &'a str {
    v[key].as_str().filter(|s| !s.is_empty()).unwrap_or(default)
}
fn compare_fields(a: &Value, b: &Value, keys: &[&str]) -> std::cmp::Ordering {
    keys.iter()
        .map(|&k| a[k].as_str())
        .cmp(keys.iter().map(|&k| b[k].as_str()))
}
fn redact(s: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (
                r"(?i)((?:api[_-]?key|secret|token|password)\s*[:=]\s*)\S+",
                "${1}[REDACTED]",
            ),
            (r"sk-[A-Za-z0-9_-]{12,}", "sk-[REDACTED]"),
            (r"\b[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}\b", "[EMAIL_REDACTED]"),
            (r"\b\d{3}-\d{2}-\d{4}\b", "[SSN_REDACTED]"),
        ]
        .into_iter()
        .map(|(p, r)| (Regex::new(p).unwrap(), r))
        .collect()
    });
    let mut text = document::redact(Cow::Borrowed(s));
    for (pattern, replacement) in RULES.iter() {
        if let Cow::Owned(updated) = pattern.replace_all(&text, *replacement) {
            text = Cow::Owned(updated);
        }
    }
    text.into_owned()
}
fn truncate(mut text: String, limit: usize, suffix: &str) -> String {
    if let Some((i, _)) = text.char_indices().nth(limit) {
        text.truncate(text[..i].trim_end().len());
        text.push_str(suffix);
    }
    text
}
fn inline(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
        .replace("<!--", "&lt;!--")
        .replace("[[", "[ [")
        .replace("]]", "] ]")
}
fn header(fields: &[(&str, &str)]) -> String {
    let mut out = String::from("---\n");
    for (key, value) in fields {
        out.push_str(&format!(
            "{key}: {}\n",
            json!(value).to_string().replace("<!--", "\\u003c!--")
        ));
    }
    out.push_str("---\n");
    out
}
fn frontmatter(text: &str) -> (Value, &str) {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or_default();
    if first.trim_end() != "---" {
        return (Value::Null, text);
    }
    let mut fields = json!({});
    let mut offset = first.len();
    for line in lines {
        offset += line.len();
        if line.trim_end() == "---" {
            return (fields, &text[offset..]);
        }
        if let Some((k, v)) = line.split_once(':') {
            fields[k.trim()] = json!(serde_json::from_str::<String>(v.trim())
                .unwrap_or_else(|_| v.trim().trim_matches(['\'', '"']).to_owned()));
        }
    }
    (Value::Null, text)
}
fn markers(text: &str) -> bool {
    text.matches(START).count() == 1
        && text.matches(END).count() == 1
        && text.find(START) < text.find(END)
}
fn save(path: &Path, content: &str) -> Result<()> {
    let parent = path.parent().ok_or("missing wiki parent")?;
    check_path(path)?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

// Never overwrite a manual page or guess at malformed boundaries. Preserve notes on both sides.
fn publish(path: &Path, mut content: String) -> Result<()> {
    if !markers(&content) {
        return Err(format!("invalid generated markers: {}", path.display()).into());
    }
    if let Some(old) = read_page(path)? {
        let (meta, old_body) = frontmatter(&old);
        let (next, _) = frontmatter(&content);
        if !markers(old_body)
            || !markers(&old)
            || ["page_type", "entity_id", "source_id", "candidate_id"]
                .iter()
                .any(|k| !meta[*k].is_null() && meta[*k] != next[*k])
        {
            return Err(format!(
                "refusing to replace unmanaged or malformed page: {}",
                path.display()
            )
            .into());
        }
        let (before, generated) = old_body.split_once(START).unwrap();
        let after = generated.split_once(END).unwrap().1;
        let notes = before
            .trim_start()
            .strip_prefix("# ")
            .and_then(|s| s.split_once('\n'))
            .map_or(before, |(_, s)| s);
        if !notes.trim().is_empty() {
            content.insert_str(content.find(START).unwrap(), notes);
        }
        content.truncate(content.find(END).unwrap() + END.len());
        content.push_str(after);
    }
    save(path, &content)
}

struct Entity {
    id: String,
    kind: String,
    label: String,
    props: Value,
}
impl Entity {
    fn sources(&self) -> Vec<&str> {
        let mut names: Vec<_> = self.props["source_files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .collect();
        if names.is_empty() {
            let source = field(&self.props, "source_file", "");
            if !source.is_empty() {
                names.push(source);
            }
        }
        names.sort_unstable();
        names.dedup();
        names
    }
}
fn entities(db: &Db<'_>) -> Result<Vec<Entity>> {
    filtered_entities(db, None)
}

fn filtered_entities(db: &Db<'_>, vault: Option<(&str, &str, &str)>) -> Result<Vec<Entity>> {
    let mut stmt = db.conn.prepare(&format!(
        "SELECT e.id,e.type,e.name,e.properties,e.scope_id,e.source_channel FROM entities e
         WHERE {VISIBLE_ENTITY} AND (?1 IS NULL OR (e.scope_id=?1 AND e.source_channel=?2))
         ORDER BY e.type,e.name,e.id"
    ))?;
    let mut rows = stmt.query(vault.map(|(scope, channel, _)| (scope, channel)).unzip())?;
    let mut entities = Vec::new();
    while let Some(row) = rows.next()? {
        let raw = row.get::<_, Option<String>>(3)?;
        let mut props = parse(raw.as_deref().filter(|s| !s.is_empty()).unwrap_or("{}"))?;
        if !props.is_object() {
            return Err("wiki entity properties must be an object".into());
        }
        if vault.is_some_and(|(_, _, id)| props["obsidian_vault"] != id) {
            continue;
        }
        props["scope_id"] = json!(row.get::<_, Option<String>>(4)?);
        props["source_channel"] = json!(row.get::<_, Option<String>>(5)?);
        entities.push(Entity {
            id: row.get(0)?,
            kind: row.get(1)?,
            label: row.get(2)?,
            props,
        });
    }
    Ok(entities)
}

pub(super) fn run(db: &Db<'_>, action: &str, args: &Value) -> Result<Value> {
    let root = expand(Path::new(field(args, "wiki_root", "~/mnemosyne/wiki")))?;
    check_path(&root)?;
    let dry = args["dry_run"] == true;
    match action {
        "contradictions" => return Ok(conflicts::list(&root, &entities(db)?, args["all"] == true)),
        "resolve" => return conflicts::resolve(db, args, dry),
        "semantic-contradictions" => {
            return semantic::discover(&root, &entities(db)?, args, !dry && args["write"] == true)
        }
        _ => (),
    }
    let write =
        !dry && (action == "rebuild" || (action == "prune" && args["apply_tombstones"] == true));
    let _lock = if write {
        Some(Lock::acquire(
            &root,
            if action == "rebuild" {
                "rebuild_from_graph"
            } else {
                "write_tombstones"
            },
            args,
        )?)
    } else {
        None
    };
    // Prevent a first lifecycle publication racing a regular graph render.
    let tx = rusqlite::Transaction::new_unchecked(
        db.conn,
        if action == "rebuild" && write {
            rusqlite::TransactionBehavior::Immediate
        } else {
            rusqlite::TransactionBehavior::Deferred
        },
    )?;
    let managed = table_exists(db.conn, "lifecycle_state")? && db.generation()? != 0;
    if action == "rebuild" {
        let vault = if let Some(pair) = args.get("vault_scope") {
            if managed {
                return Err("vault publication requires a versionless graph".into());
            }
            let scope = pair[0].as_str().ok_or("missing vault scope")?;
            db.document_scope(Some(scope))?;
            Some((
                scope,
                pair[1].as_str().ok_or("missing vault channel")?,
                pair[2].as_str().ok_or("missing vault identity")?,
            ))
        } else {
            None
        };
        let mut result = if managed {
            drop(tx);
            let index = root.join("index.md");
            check_path(&index)?;
            if dry {
                json!({"paths":[index]})
            } else {
                let db_path = db
                    .conn
                    .path()
                    .filter(|s| !s.is_empty())
                    .ok_or("lifecycle publication requires a file database")?;
                db.rebuild_wiki(Path::new(db_path), &root)?
            }
        } else {
            let entities = filtered_entities(db, vault)?;
            let filter = vault.map(|(scope, channel, _)| (scope, channel));
            let paths = render::rebuild(db, &root, &entities, args, dry, filter)?;
            json!({"paths":paths})
        };
        let count = result["paths"].as_array().unwrap().len();
        result["count"] = json!(count);
        result["path_count"] = json!(count);
        result["dry_run"] = json!(dry);
        result["rebuilt"] = json!(!dry);
        result["wiki_root"] = json!(root);
        return Ok(result);
    }
    if !matches!(action, "status" | "lint" | "prune") {
        return Err(format!("unknown wiki action: {action}").into());
    }
    let entities = entities(db)?;
    let stats = if action == "status" {
        crate::query::stats(db.conn)?
    } else {
        Value::Null
    };
    let state = if managed { Some(db.state()?) } else { None };
    drop(tx);
    audit::inspect(&root, &entities, action, args, stats, state.as_ref(), write)
}
