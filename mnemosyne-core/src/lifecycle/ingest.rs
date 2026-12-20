//! Versionless ingestion. Never mix its cache or graph writes with lifecycle revisions.
use super::*;
use crate::{
    code, documents,
    graph_common::{resolved_name, table_exists},
    Result,
};
use graph_write::{Fields, Record};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

struct Job<'a> {
    action: &'a str,
    scope: Option<&'a str>,
    channel: &'a str,
    domain: &'a str,
    model: Option<&'a extract::Model<'a>>,
    args: &'a Value,
    dry: bool,
    stats: bool,
    namespace: String,
}

fn writable(db: &Db) -> WriteResult<()> {
    if db.generation()? != 0 {
        return Err(invalid(
            "lifecycle database: use ingest index or lifecycle apply",
        ));
    }
    Ok(())
}

fn merge(props: &mut Value, item: &Value, source: &str, stamp: &str) -> WriteResult<()> {
    let obj = props
        .as_object_mut()
        .ok_or_else(|| invalid("invalid stored properties"))?;
    obj.entry("source_file").or_insert_with(|| source.into());
    let files = obj
        .entry("source_files")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| invalid("invalid source_files"))?;
    if !files.iter().any(|v| v == source) {
        files.push(source.into());
    }
    if let Some(locator) = item["locator"].as_str() {
        obj.insert("locator".into(), locator.into());
    }
    if let Some(name) = item["name"].as_str() {
        obj.entry("label").or_insert_with(|| name.into());
    }
    if let Some(values) = item["properties"].as_object() {
        for (key, v) in values {
            if RESERVED.contains(&key.as_str())
                || key == "tombstoned_at"
                || v.is_null()
                || v == ""
                || v.as_array().is_some_and(Vec::is_empty)
            {
                continue;
            }
            if let Some(old) = obj.get(key).filter(|old| !old.is_null() && *old != "") {
                if old == v {
                    continue;
                }
                let conflict = json!({"existing":old,"incoming":v,"source_file":source,"source_id":&sha1_smol::Sha1::from(source).digest().to_string()[..10],"detected_at":stamp,"seen_at":stamp,"resolution":"unresolved"});
                let list = obj
                    .entry("conflicts")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or_else(|| invalid("invalid conflicts"))?
                    .entry(key)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or_else(|| invalid("invalid conflict list"))?;
                if !list.iter().any(|c| {
                    c["existing"] == conflict["existing"]
                        && c["incoming"] == *v
                        && c["source_file"] == source
                }) {
                    list.push(conflict);
                }
            } else {
                obj.insert(key.clone(), v.clone());
            }
        }
    }
    Ok(())
}

impl Job<'_> {
    fn id(&self, key: &str) -> String {
        format!("ingest:{}", sha256(&format!("{}:{key}", self.namespace)))
    }

    fn store(&self, db: &Db, graph: &Value, source: &str) -> WriteResult<()> {
        let stamp = now();
        for (group, sql) in [
            (
                "entities",
                "SELECT type,name,properties,scope_id,source_channel FROM entities WHERE id=?",
            ),
            (
                "relations",
                "SELECT properties,scope_id,source_channel FROM relations WHERE id=?",
            ),
        ] {
            for item in graph[group]
                .as_array()
                .ok_or_else(|| invalid("invalid extraction"))?
            {
                let relation = group == "relations";
                let id = if relation {
                    self.id(&encode(&(
                        &item["source_id"],
                        &item["relation_type"],
                        &item["target_id"],
                    ))?)
                } else {
                    self.id(text(item, "id")?)
                };
                let old = db.one(sql, [&id])?;
                let mut props = json!({});
                if let Some(row) = &old {
                    if row["scope_id"].as_str() != self.scope
                        || row["source_channel"] != self.channel
                    {
                        return Err(invalid(
                            "ingest identity belongs to a different scope or channel",
                        ));
                    }
                    props = parse(text(row, "properties")?)?;
                }
                merge(&mut props, item, source, &stamp)?;
                if self.action == "obsidian" {
                    props["obsidian_vault"] = self.args["obsidian_vault"].clone();
                }
                let fields = if relation {
                    if old.is_some() {
                        Fields::RelationUpdate
                    } else {
                        Fields::Relation(
                            self.id(text(item, "source_id")?),
                            self.id(text(item, "target_id")?),
                            text(item, "relation_type")?.into(),
                        )
                    }
                } else {
                    let kind = text(item, "type")?;
                    let name = text(item, "name")?;
                    if old
                        .as_ref()
                        .is_some_and(|r| r["name"] != name || r["type"] != kind)
                    {
                        return Err(invalid("conflicting extracted entity identity"));
                    }
                    if tools::requires_review(kind) {
                        return Err(invalid("curated entity requires manual approval"));
                    }
                    Fields::Entity(kind.into(), name.into())
                };
                let record = Record {
                    id,
                    fields,
                    create: old.is_none(),
                    properties: encode(&props)?,
                    stamp: stamp.clone(),
                    scope_id: self.scope.map(String::from),
                    channel: Some(self.channel.into()),
                    content_hash: None,
                    skip_unchanged: false,
                };
                db.validate_record(&record)?;
                if old
                    .as_ref()
                    .is_none_or(|r| r["properties"] != record.properties)
                {
                    record.write(db)?;
                }
            }
        }
        Ok(())
    }

    fn cached(&self, db: &Db, key: &str) -> WriteResult<Option<String>> {
        let row = if self.action == "extract" {
            if !table_exists(db.conn, "extraction_tracking")? {
                return Ok(None);
            }
            db.one(
                "SELECT content_hash FROM extraction_tracking WHERE file_path=? AND domain=?",
                (key, self.domain),
            )?
        } else {
            if !table_exists(db.conn, "ingest_cache")? {
                return Ok(None);
            }
            db.one(
                "SELECT content_hash FROM ingest_cache WHERE file_path=?",
                [key],
            )?
        };
        Ok(row.and_then(|r| r["content_hash"].as_str().map(String::from)))
    }

    fn process(
        &self,
        db: &Db,
        source: &str,
        raw: &str,
        hash: &str,
        file: Option<&Path>,
        archive: Option<&Path>,
    ) -> Result<Value> {
        let content = inputs::body(raw);
        document::check_header(content, self.scope, self.channel)?;
        let mut out = json!({"source":source,"content_hash":hash,"entities_added":0,"relations_added":0,"skipped":false,"dry_run":self.dry});
        if content.contains("<!-- MNEMOSYNE:GENERATED:START -->") {
            out["skipped"] = true.into();
            out["skip_reason"] = "generated".into();
            return Ok(out);
        }
        let extraction = self.action == "extract";
        let digest = if extraction { &hash[..16] } else { hash };
        let key = if self.scope.is_none()
            && self.model.is_none()
            && (extraction || self.domain == "daily")
            && self.channel == "cli"
        {
            source.to_owned()
        } else {
            format!("native:{}:{source}", self.namespace)
        };
        let previous = self.cached(db, &key)?;
        out["new"] = previous.is_none().into();
        if previous.as_deref() == Some(digest) && (!extraction || self.args["incremental"] == true)
        {
            out["skipped"] = true.into();
            out["skip_reason"] = "unchanged".into();
            return Ok(out);
        }
        if self.stats {
            return Ok(out);
        }
        let code = file.filter(|f| code_index::language(f).is_ok());
        let mut graph = if let Some(file) = code {
            let (entities, relations) =
                code_index::evidence(&format!("module:{}", sha256(source)), file, content)?;
            json!({"entities":entities,"relations":relations})
        } else {
            extract::text(content, self.domain, self.model)?
        };
        if code.is_some() && self.model.is_some() {
            let mut semantic = extract::text(content, self.domain, self.model)?;
            for group in ["entities", "relations"] {
                graph[group]
                    .as_array_mut()
                    .unwrap()
                    .append(semantic[group].as_array_mut().unwrap());
            }
        }
        normalize_numbers(&mut graph)?;
        let count = graph["entities"].as_array().unwrap().len();
        out["entities_added"] = count.into();
        out["relations_added"] = graph["relations"].as_array().unwrap().len().into();
        let tree = code.is_none() && self.scope.is_none() && longdoc::is_long(content);
        out["long_document"] = tree.into();
        if self.dry {
            return Ok(out);
        }
        let archived = archive
            .map(|root| inputs::archive(root, source, content, self.domain))
            .transpose()?;
        let archived_key = archived
            .as_ref()
            .map(|path| -> Result<String> {
                Ok(resolved_name(&path.canonicalize()?)?.into_owned())
            })
            .transpose()?;
        out["raw_path"] = json!(archived_key);
        db.transaction(false,||{
            writable(db)?;
            if self.action == "obsidian" && self.scope == Some("personal") {
                db.exec("INSERT INTO scopes(id,scope_type,name,source_channel,created_at)
                    VALUES('personal','project','personal',?,?) ON CONFLICT(id) DO NOTHING", (self.channel,now()))?;
            }
            db.document_scope(self.scope)?;
            if self.cached(db,&key)?!=previous{return Err(invalid("source changed during extraction; retry"));}
            self.store(db,&graph,source)?;
            if tree {longdoc::store(db,&hash[..16],&document::redact(Cow::Borrowed(content)))?;}
            if extraction {
                db.batch("CREATE TABLE IF NOT EXISTS extraction_tracking(file_path TEXT NOT NULL,content_hash TEXT NOT NULL,domain TEXT NOT NULL,last_extracted_at TEXT NOT NULL,entity_count INTEGER DEFAULT 0,PRIMARY KEY(file_path,domain))")?;
                db.write_one("INSERT OR REPLACE INTO extraction_tracking(file_path,content_hash,domain,last_extracted_at,entity_count) VALUES (?,?,?,?,?)",(&key,digest,self.domain,now(),count))?;
            }else{
                db.batch("CREATE TABLE IF NOT EXISTS ingest_cache(file_path TEXT PRIMARY KEY,content_hash TEXT NOT NULL,ingested_at TEXT NOT NULL)")?;
                let save=|path:&str|db.write_one("INSERT OR REPLACE INTO ingest_cache(file_path,content_hash,ingested_at) VALUES (?,?,?)",(path,digest,now()));
                save(&key)?;
                if let Some(path)=archived_key {save(&format!("{}{path}",&key[..key.len()-source.len()]))?;}
            }
            Ok(())
        })?;
        if self.args["wiki_excerpts"] == true && self.args["wiki_root"].is_string() {
            out["source_text"] = document::redact(Cow::Borrowed(content))
                .chars()
                .take(2000)
                .collect::<String>()
                .into();
        }
        Ok(out)
    }

    fn file(&self, db: &Db, file: &Path) -> Result<Value> {
        let source = resolved_name(&file.canonicalize()?)?.into_owned();
        let limit = if code_index::language(file).is_ok() {
            code::MAX_BYTES
        } else {
            50 * 1024 * 1024
        };
        let (hash, bytes) = documents::snapshot(file, Some(limit))?;
        self.process(
            db,
            &source,
            document::source_text(&bytes, &source)?,
            &hash,
            Some(file),
            None,
        )
    }
}

fn raw_root(args: &Value) -> Result<PathBuf> {
    if let Some(root) = args["raw_root"].as_str() {
        return Ok(root.into());
    }
    Ok(std::env::home_dir()
        .ok_or("missing home directory")?
        .join("mnemosyne/raw"))
}

pub(super) fn run(db: &Db, action: &str, mut args: Value, model: Option<&str>) -> Result<Value> {
    let model = if action == "obsidian" {
        None
    } else {
        extract::Model::configured(model)
    };
    let model = model.as_ref();
    db.require_intact()?;
    let stats = args["stats"] == true;
    let dry = stats || args["dry_run"] == true;
    if !dry {
        writable(db)?;
    }
    if let Some(project) = args["project"].as_str() {
        let row=db.one("SELECT id FROM scopes WHERE name=? AND scope_type='project' AND source_channel IS NOT 'work-slack'",[project])?.ok_or("unknown project")?;
        if !args["scope_id"].is_null() && args["scope_id"] != row["id"] {
            return Err("project and scope differ".into());
        }
        args["scope_id"] = row["id"].clone();
    }
    let scope = args["scope_id"].as_str();
    let vault = action == "obsidian";
    if vault && scope == Some("personal") {
        // The default project is materialized only with the first committed vault file.
        db.validate_scope(scope)?;
    } else {
        db.document_scope(scope)?;
    }
    let channel = args["source_channel"].as_str().unwrap_or("mcp").trim();
    if channel.is_empty() || db.isolated(channel) {
        return Err("invalid or isolated source channel".into());
    }
    let domain = args["domain"].as_str().unwrap_or("daily");
    let auto = vault && domain == "auto";
    if !auto && !matches!(domain, "daily" | "coding" | "legal") {
        return Err("invalid domain".into());
    }
    let namespace = |domain: &str| {
        let key = (scope, channel, domain, model);
        if vault {
            digest(&(key, &args["obsidian_vault"]))
        } else {
            digest(&key)
        }
    };
    let mut job = Job {
        action,
        scope,
        channel,
        domain,
        model,
        args: &args,
        dry,
        stats,
        namespace: namespace(domain)?,
    };
    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut pruned = 0;
    let target = match action {
        "add" => match (args["target"].as_str(), args["text"].as_str()) {
            (None, Some(s)) if !s.trim().is_empty() => {
                let hash = sha256(s);
                let source = format!("text://{hash}");
                results.push(job.process(
                    db,
                    &source,
                    s,
                    &hash,
                    None,
                    args["raw_root"].as_str().map(Path::new),
                )?);
                None
            }
            (Some(s), None)
                if s.split_once("://").is_some_and(|(scheme, _)| {
                    scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
                }) =>
            {
                let content = inputs::fetch(s)?;
                let hash = sha256(&inputs::archived_text(s, &content));
                results.push(job.process(db, s, &content, &hash, None, Some(&raw_root(&args)?))?);
                None
            }
            (Some(s), None) if !s.trim().is_empty() => Some(PathBuf::from(s)),
            _ => return Err("provide exactly one target or nonempty text".into()),
        },
        "extract" => Some(PathBuf::from(text(&args, "source")?)),
        "obsidian" => Some(PathBuf::from(text(&args, "path")?)),
        "update" => Some(match args["path"].as_str() {
            Some(p) => p.into(),
            None => raw_root(&args)?,
        }),
        _ => return Err("unknown ingest action".into()),
    };
    if let Some(root) = target.as_ref() {
        let extensions = code::EXTENSIONS
            .into_iter()
            .chain([
                ".md",
                ".markdown",
                ".txt",
                ".json",
                ".yml",
                ".yaml",
                ".java",
                ".rb",
            ])
            .map(String::from)
            .collect::<Vec<_>>();
        let mut excluded: Vec<PathBuf> = args["exclude"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect();
        if let Some(wiki) = args["wiki_root"].as_str() {
            excluded.push(wiki.into());
        }
        let files = match documents::discover(root, &extensions, &excluded, true)? {
            Some(files) => files,
            None if vault => return Err("hidden, linked or excluded Obsidian input".into()),
            None => Vec::new(),
        };
        let directory = root.is_dir();
        if files.is_empty() && !directory {
            return Err("unsupported or excluded input".into());
        }
        const DOMAINS: [&str; 3] = ["coding", "daily", "legal"];
        for file in files {
            if auto {
                let inferred = DOMAINS
                    .into_iter()
                    .find(|name| {
                        file.iter()
                            .any(|part| part.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
                    })
                    .unwrap_or("daily");
                if job.domain != inferred {
                    job.domain = inferred;
                    job.namespace = namespace(inferred)?;
                }
            }
            match job.file(db, &file) {
                Ok(v) if vault && directory && v["skip_reason"] == "generated" => (),
                Ok(v) => results.push(v),
                Err(e) if directory => errors.push(json!({"source":file,"error":e.to_string()})),
                Err(e) => return Err(e),
            }
        }
        if (action == "update" || vault)
            && args["prune"] == true
            && !dry
            && directory
            && errors.is_empty()
            && table_exists(db.conn, "ingest_cache")?
        {
            let base = root.canonicalize()?;
            let base = Path::new(resolved_name(&base)?.as_ref()).to_owned();
            let prefixes = if auto {
                DOMAINS
                    .into_iter()
                    .map(|d| Ok(format!("native:{}:", namespace(d)?)))
                    .collect::<WriteResult<Vec<_>>>()?
            } else {
                vec![format!("native:{}:", job.namespace)]
            };
            db.transaction(false, || {
                writable(db)?;
                for row in db.all("SELECT file_path FROM ingest_cache", ())? {
                    let key = text(&row, "file_path")?;
                    let path = match prefixes.iter().find_map(|prefix| key.strip_prefix(prefix)) {
                        Some(p) => Path::new(p),
                        None if scope.is_none()
                            && model.is_none()
                            && domain == "daily"
                            && channel == "cli" =>
                        {
                            Path::new(key)
                        }
                        None => continue,
                    };
                    if path.starts_with(&base) && !path.try_exists()? {
                        pruned += db.exec("DELETE FROM ingest_cache WHERE file_path=?", [key])?;
                    }
                }
                Ok(())
            })?;
        }
    }
    let mut entities = 0u64;
    let mut relations = 0u64;
    let mut skipped = 0usize;
    let mut new = 0usize;
    let mut sources = Vec::new();
    for r in &mut results {
        entities += r["entities_added"].as_u64().unwrap_or(0);
        relations += r["relations_added"].as_u64().unwrap_or(0);
        if r["skipped"] == true {
            skipped += 1;
        } else if r["new"] == true {
            new += 1;
        }
        if !dry
            && args["wiki_root"].is_string()
            && r["skip_reason"] != "generated"
            && (!vault || r["skipped"] != true)
        {
            let excerpt = r.as_object_mut().unwrap().remove("source_text");
            sources.push(json!({"ingest_source":r["source"],"content_hash":r["content_hash"],"wiki_excerpts":excerpt.is_some(),"source_text":excerpt}));
        }
    }
    let processed = results.len() - skipped;
    let mut out = json!({"ok":errors.is_empty(),"domain":domain,"dry_run":dry,"source":target,"files_processed":processed,"files_skipped":skipped,"files_failed":errors.len(),"total":results.len()+errors.len(),"changed":processed-new,"new_files":new,"unchanged":skipped,"pruned":pruned,"entities_added":entities,"relations_added":relations,"entities_extracted":entities,"relations_extracted":relations,"entities_stored":if dry{0}else{entities},"relations_stored":if dry{0}else{relations},"errors":errors});
    if action == "add" && results.len() == 1 {
        out.as_object_mut()
            .unwrap()
            .append(results[0].as_object_mut().unwrap());
    } else {
        out["results"] = Value::Array(results);
    }
    if !sources.is_empty() {
        let mut wiki = json!({"wiki_root":args["wiki_root"],"ingest_sources":sources});
        if vault {
            wiki["vault_scope"] = json!([scope, channel, args["obsidian_vault"]]);
        }
        match pages::run(db, "rebuild", &wiki) {
            Ok(result) => out["wiki"] = result,
            Err(e) => {
                out["ok"] = false.into();
                out["graph_committed"] = (processed > 0).into();
                out["wiki_error"] = e.to_string().into();
            }
        }
    }
    Ok(out)
}
