use super::*;
use walkdir::WalkDir;

fn issue(level: &str, code: &str, path: &str, message: &str) -> Value {
    json!({"severity":level,"code":code,"path":path,"message":message})
}
fn stale(
    kind: &str,
    path: &str,
    entity_id: &str,
    source_id: &str,
    source: &str,
    text: &str,
) -> Value {
    let cleanup = "write tombstone before any manual cleanup";
    let (risk,reason,action)=match kind {
        "stale-wiki-entity-page"=>("high","entity page identity is no longer present in the graph database",cleanup),
        "stale-wiki-source-page"=>("high","source page identity is no longer referenced by graph entity source metadata",cleanup),
        "missing-raw-source"=>("medium","source page raw_path no longer exists on disk; this does not imply the graph fact is false","review source lifecycle and keep page unless intentionally archived"),
        "graph-entity-missing-source"=>("medium","graph entity source_file/source_files entry no longer exists on disk; fact is retained for review","review upstream source lifecycle before changing graph facts"),
        _=>unreachable!(),
    };
    let mut item = json!({"kind":kind,"path":path,"entity_id":entity_id,"source_id":source_id,"source":source,"reason":reason});
    let id = short_hash(&item.to_string());
    let notes = text.split_once(END).map_or("", |(_, suffix)| suffix.trim());
    let preview = redact(notes)
        .replace("[[", "[ [")
        .replace("<!--", "&lt;!--")
        .replace("```", "` ` `");
    let preview = if preview.chars().nth(500).is_some() {
        truncate(preview, 497, "...")
    } else {
        preview
    };
    item["candidate_id"] = json!(format!("stale_{id}"));
    item["risk"] = json!(risk);
    item["recommended_action"] = json!(action);
    item["manual_note_preview"] = json!(preview);
    item
}
fn tombstone(root: &Path, item: &Value, time: &str) -> Result<PathBuf> {
    let get = |key| field(item, key, "");
    let id = get("candidate_id");
    let path = root.join("tombstones").join(format!("{id}.md"));
    let meta = header(&[
        ("page_type", "tombstone"),
        ("candidate_id", id),
        ("kind", get("kind")),
        ("risk", get("risk")),
        ("original_path", get("path")),
        ("entity_id", get("entity_id")),
        ("source_id", get("source_id")),
        ("source", get("source")),
        ("created_at", time),
    ]);
    let display = |key| inline(field(item, key, "n/a"));
    let text=format!("{meta}# Tombstone: {id}\n\n{START}\n\n## Stale candidate\n\n- **Kind**: `{}`\n- **Risk**: `{}`\n- **Reason**: {}\n- **Original path**: `{}`\n- **Entity ID**: `{}`\n- **Source ID**: `{}`\n- **Source**: `{}`\n- **Deletes performed**: `0`\n- **Recommended action**: {}\n\n## Manual note recovery preview\n\n```text\n{}\n```\n\n{END}\n",get("kind"),get("risk"),get("reason"),display("path"),display("entity_id"),display("source_id"),display("source"),get("recommended_action"),field(item,"manual_note_preview","_No manual notes detected outside generated markers._"));
    publish(&path, text)?;
    Ok(path)
}
fn semantic(root: &Path, warnings: &mut Vec<Value>) -> Result<Value> {
    let path = root.join("review/semantic-contradictions.json");
    let payload = match read_page(&path)? {
        Some(s) => match parse(&s) {
            Ok(v) => v,
            Err(_) => {
                warnings.push(issue(
                    "warning",
                    "invalid-semantic-review",
                    "review/semantic-contradictions.json",
                    "Could not parse review data",
                ));
                Value::Null
            }
        },
        None => Value::Null,
    };
    let items = payload["candidates"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut open = 0;
    for item in items {
        if matches!(
            field(item, "status", "candidate"),
            "candidate" | "needs_review"
        ) {
            open += 1;
            warnings.push(issue("warning","semantic-contradiction-candidate",&format!("semantic:{}",field(item,"candidate_id","")),&format!("Semantic review candidate for {} claim_type={}; local heuristic only, not a truth judgment",field(item,"subject_label",""),field(item,"claim_type",""))));
        }
    }
    Ok(
        json!({"schema":field(&payload,"schema","mnemosyne.semantic_contradiction_candidates.v1"),"persisted":payload["persisted"].as_bool().unwrap_or(!payload.is_null()),"processing_mode":field(&payload,"processing_mode","not-run"),"remote_model":payload["remote_model"]==true,"total":payload["count"].as_u64().unwrap_or(items.len() as u64),"open":payload["open_count"].as_u64().unwrap_or(open),"by_claim_type":payload.get("by_claim_type").cloned().unwrap_or_else(||json!({}))}),
    )
}
fn inventory(root: &Path) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    for item in WalkDir::new(root)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
    {
        let item = item?;
        let path = item.path();
        check_path(path)?;
        if item.file_type().is_file()
            && path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("md"))
        {
            let name = path
                .strip_prefix(root)?
                .to_str()
                .ok_or("wiki filename not UTF-8")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            files.insert(name);
        }
    }
    Ok(files)
}
fn missing(name: &str) -> Result<bool> {
    match local_path(name)? {
        Some(path) => Ok(!path.try_exists()?),
        None => Ok(false),
    }
}
fn counts<'a>(items: &'a [Value], key: &str) -> BTreeMap<&'a str, usize> {
    let mut counts = BTreeMap::new();
    for item in items {
        *counts.entry(field(item, key, "")).or_default() += 1;
    }
    counts
}

pub(super) fn inspect(
    root: &Path,
    entities: &[Entity],
    action: &str,
    args: &Value,
    graph: Value,
    state: Option<&Value>,
    write: bool,
) -> Result<Value> {
    static LINKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[([^\]]+)\]\]").unwrap());
    let exists = root.try_exists()?;
    let root_name = root.to_string_lossy();
    let prune = action == "prune";
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    let mut candidates = Vec::new();
    let mut last_log = None;
    let mut entity_pages = 0;
    let mut source_pages = 0;
    let mut page_count = 0;
    if !exists {
        warnings.push(issue(
            "warning",
            "missing-wiki-root",
            &root_name,
            "Wiki root does not exist",
        ));
    } else {
        let pages = inventory(root)?;
        page_count = pages.len();
        let stems: HashSet<_> = pages.iter().map(|s| &s[..s.len() - 3]).collect();
        let names: HashSet<_> = stems
            .iter()
            .map(|s| s.rsplit('/').next().unwrap())
            .collect();
        let mut seen = HashMap::new();
        let mut source_ids = HashSet::new();
        let mut entity_ids = HashSet::new();
        for e in entities {
            entity_ids.insert(e.id.as_str());
            let sources = e.sources();
            if sources.is_empty() {
                source_ids.insert(short_hash("graph://rebuild"));
            }
            for source in sources {
                source_ids.insert(short_hash(source));
                if missing(source)? {
                    candidates.push(stale(
                        "graph-entity-missing-source",
                        "",
                        &e.id,
                        "",
                        source,
                        "",
                    ));
                }
            }
        }
        for path in &pages {
            let regular = path.split('/').count() == 3;
            let entity = regular && path.starts_with("entities/");
            let source = regular && path.starts_with("sources/");
            if prune && !entity && !source {
                continue;
            }
            let text = fs::read_to_string(root.join(path))?;
            let (meta, body) = frontmatter(&text);
            let get = |key| field(&meta, key, "");
            if get("source_channel") == "work-slack" {
                continue;
            }
            if entity {
                entity_pages += 1;
                let id = get("entity_id");
                if !id.is_empty() && !entity_ids.contains(id) {
                    candidates.push(stale("stale-wiki-entity-page", path, id, "", "", &text));
                }
            }
            if source {
                source_pages += 1;
                let id = get("source_id");
                if !id.is_empty() && !source_ids.contains(id) {
                    candidates.push(stale(
                        "stale-wiki-source-page",
                        path,
                        "",
                        id,
                        field(&meta, "source", get("original_source")),
                        &text,
                    ));
                }
                if missing(get("raw_path"))? {
                    candidates.push(stale(
                        "missing-raw-source",
                        path,
                        "",
                        id,
                        get("raw_path"),
                        &text,
                    ));
                }
            }
            if prune {
                continue;
            }
            if path == "log.md" {
                last_log = text
                    .lines()
                    .rev()
                    .find(|s| s.starts_with("## ["))
                    .map(str::to_owned);
            }
            if (text.contains(START) || text.contains(END)) && !markers(&text) {
                errors.push(issue(
                    "error",
                    "malformed-generated-block",
                    path,
                    "Generated marker count or ordering mismatch",
                ));
            }
            if (path.starts_with("entities/")
                || path.starts_with("sources/")
                || matches!(path.as_str(), "index.md" | "log.md"))
                && meta.as_object().is_none_or(|m| m.is_empty())
            {
                errors.push(issue(
                    "error",
                    "missing-frontmatter",
                    path,
                    "Required YAML frontmatter is missing",
                ));
            }
            let kind = get("page_type");
            let id = field(&meta, "entity_id", get("source_id"));
            if !kind.is_empty() && !id.is_empty() {
                if let Some(prior) = seen.insert((kind.to_owned(), id.to_owned()), path) {
                    warnings.push(issue(
                        "warning",
                        "duplicate-identity",
                        path,
                        &format!("Same {kind} identity as {prior}"),
                    ));
                }
            }
            if kind == "lifecycle-index" {
                if state.is_none_or(|s| {
                    s["wiki_dirty"] == true
                        || get("graph_generation").parse::<i64>().ok() != s["generation"].as_i64()
                }) {
                    warnings.push(issue(
                        "warning",
                        "stale-lifecycle-index",
                        path,
                        "Lifecycle graph changed; rebuild the index",
                    ));
                }
                continue;
            }
            for m in LINKS.captures_iter(body) {
                let target = &m[1];
                if ["https://", "http://", "graph:", "entity:"]
                    .iter()
                    .any(|p| target.starts_with(p))
                {
                    continue;
                }
                let bare = target.split(['|', '#']).next().unwrap();
                if !stems.contains(bare) && !names.contains(bare.rsplit('/').next().unwrap()) {
                    errors.push(issue(
                        "error",
                        "broken-link",
                        path,
                        &format!("Broken link: [[{target}]]"),
                    ));
                }
            }
        }
        if state.is_none() && entity_pages < entities.len() {
            warnings.push(issue(
                "warning",
                "graph-wiki-count-mismatch",
                &root_name,
                "Graph has more entities than wiki entity pages",
            ));
        }
        if state.is_some() && !pages.contains("index.md") {
            warnings.push(issue(
                "warning",
                "missing-lifecycle-index",
                &root_name,
                "Lifecycle index is missing",
            ));
        }
    }
    candidates.sort_by(|a, b| {
        ["risk", "kind", "path", "entity_id", "source_id", "source"]
            .into_iter()
            .map(|k| field(a, k, "").cmp(field(b, k, "")))
            .find(|ord| !ord.is_eq())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let risks = counts(&candidates, "risk");
    let kinds = counts(&candidates, "kind");
    if prune {
        let time = now();
        let mut paths = Vec::new();
        if write {
            for item in &candidates {
                paths.push(tombstone(root, item, &time)?);
            }
        }
        return Ok(
            json!({"wiki_root":root,"generated_at":time,"dry_run":!write,"action":if write {"tombstones_written"}else{"plan"},"preserved":"no entities, relations, raw sources, or graph rows were deleted","deletes_performed":0,"tombstones_written":paths.len(),"tombstone_paths":paths,"count":candidates.len(),"risk_counts":risks,"kind_counts":kinds,"candidates":candidates}),
        );
    }
    let contradictions = conflicts::stats(entities, &mut warnings, exists);
    for item in &candidates {
        let get = |key| field(item, key, "");
        warnings.push(issue(
            "warning",
            "stale-candidate",
            field(item, "path", get("entity_id")),
            &format!(
                "{}: {}; risk={}; action={}",
                get("kind"),
                get("reason"),
                get("risk"),
                get("recommended_action")
            ),
        ));
    }
    let semantic = semantic(root, &mut warnings)?;
    if action == "lint" {
        return Ok(
            json!({"wiki_root":root,"ok":errors.is_empty() && (args["strict"]!=true || warnings.is_empty()),"error_count":errors.len(),"warning_count":warnings.len(),"errors":errors,"warnings":warnings}),
        );
    }
    Ok(
        json!({"wiki_root":root,"exists":exists,"pages":page_count,"entity_pages":entity_pages,"source_pages":source_pages,"last_log_entry":last_log,"broken_links":errors.iter().filter(|e|e["code"]=="broken-link").count(),"lint_errors":errors.len(),"lint_warnings":warnings.len(),"graph":graph,"contradictions":contradictions,"stale":{"total":candidates.len(),"by_kind":kinds,"by_risk":risks},"semantic_contradictions":semantic}),
    )
}
