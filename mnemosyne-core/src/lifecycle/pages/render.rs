use super::*;
use std::fmt::Write as _;

const GUIDE: &str = "## Editing guidance\n\n- This generated section is replaced by `mnemosyne add`, `mnemosyne update`, and `mnemosyne wiki rebuild`.\n- Add human notes outside the `MNEMOSYNE:GENERATED` markers, preferably under `## Notes`.\n- Raw sources plus the graph database remain authoritative; editor pages are readable views plus manual notes.";

fn slug(s: &str) -> String {
    static INVALID: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9가-힣._-]+").unwrap());
    let lower = s.trim().to_lowercase();
    let replaced = INVALID.replace_all(&lower, "-");
    let slug = replaced.trim_matches(['-', '.', '_']);
    if slug.is_empty() {
        return "untitled".into();
    }
    let base = slug.split('.').next().unwrap();
    let reserved = matches!(base, "con" | "prn" | "aux" | "nul")
        || (base.starts_with("com") || base.starts_with("lpt"))
            && base.len() == 4
            && base.as_bytes()[3].is_ascii_digit();
    let mut name = if reserved {
        format!("_{slug}")
    } else {
        slug.to_owned()
    };
    if name.len() > 180 {
        let suffix = short_hash(&name);
        name.truncate(name.floor_char_boundary(180));
        name.push('-');
        name.push_str(&suffix);
    }
    name
}

fn source_name(source: &str) -> (&str, String) {
    if source.starts_with("text://") {
        return (source, slug(source));
    }
    if source.starts_with("http://") || source.starts_with("https://") {
        let name = source
            .split('?')
            .next()
            .unwrap()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap();
        return (source, slug(name));
    }
    let title = source
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(source);
    (
        title,
        slug(
            Path::new(title)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(title),
        ),
    )
}

fn reserve(
    root: &Path,
    used: &mut HashSet<String>,
    base: String,
    key: &str,
    id: &str,
) -> Result<String> {
    for suffix in [false, true] {
        let name = if suffix {
            format!("{base}-{}.md", short_hash(id))
        } else {
            format!("{base}.md")
        };
        if used.contains(&name) {
            continue;
        }
        if let Some(old) = read_page(&root.join(&name))? {
            let (meta, _) = frontmatter(&old);
            if meta[key] != id {
                continue;
            }
        }
        used.insert(name.clone());
        return Ok(name);
    }
    Err(format!("wiki page identity collision: {base}").into())
}
fn link(path: &str, title: &str) -> String {
    format!(
        "[[{}|{}]]",
        path.strip_suffix(".md").unwrap(),
        inline(title).replace(']', "&#93;")
    )
}
fn start(fields: &[(&str, &str)], title: &str) -> String {
    format!(
        "{}# {}\n\n{START}\n\n{GUIDE}\n\n",
        header(fields),
        inline(title)
    )
}
fn bullets(out: &mut String, lines: impl IntoIterator<Item = impl AsRef<str>>, empty: &str) {
    let before = out.len();
    for line in lines {
        writeln!(out, "- {}", line.as_ref()).unwrap();
    }
    if before == out.len() {
        writeln!(out, "- _{empty}_").unwrap();
    }
}
fn domain(items: &[usize], entities: &[Entity]) -> &'static str {
    for &i in items {
        let e = &entities[i];
        match field(&e.props, "domain", "") {
            "coding" => return "coding",
            "daily" => return "daily",
            "legal" => return "legal",
            _ if matches!(
                e.kind.as_str(),
                "function" | "class" | "module" | "api" | "dependency"
            ) =>
            {
                return "coding"
            }
            _ => (),
        }
    }
    "daily"
}
fn common<'a>(items: &[usize], entities: &'a [Entity], key: &str, default: &'a str) -> &'a str {
    let mut fields = items
        .iter()
        .filter_map(|&i| entities[i].props[key].as_str())
        .filter(|s| !s.is_empty());
    let first = fields.next().unwrap_or(default);
    if fields.all(|s| s == first) {
        first
    } else {
        default
    }
}
fn confidence(e: &Entity) -> (String, String) {
    let score = e.props["confidence_score"].as_f64().unwrap_or(1.0);
    (
        inline(field(&e.props, "confidence", "EXTRACTED")),
        score.to_string(),
    )
}

struct Edge {
    from: usize,
    to: usize,
    kind: String,
}
impl Edge {
    fn line(&self, label: impl Fn(usize) -> String) -> String {
        format!(
            "{} --`{}`--> {}",
            label(self.from),
            self.kind,
            label(self.to)
        )
    }
}

pub(super) fn rebuild(
    db: &Db<'_>,
    root: &Path,
    entities: &[Entity],
    args: &Value,
    dry: bool,
    vault: Option<(&str, &str)>,
) -> Result<Vec<PathBuf>> {
    let time = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let mut used = HashSet::new();
    let mut entity_paths = Vec::new();
    let mut ids = HashMap::new();
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (i, e) in entities.iter().enumerate() {
        ids.insert(e.id.as_str(), i);
        let stem = slug(if e.label.is_empty() { &e.id } else { &e.label });
        let path = reserve(
            root,
            &mut used,
            format!("entities/{}/{stem}", slug(&e.kind)),
            "entity_id",
            &e.id,
        )?;
        entity_paths.push(path);
        let sources = e.sources();
        if sources.is_empty() {
            groups.entry("graph://rebuild").or_default().push(i);
        }
        for s in sources {
            groups.entry(s).or_default().push(i);
        }
    }
    let events: HashMap<_, _> = args["ingest_sources"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(std::iter::once(args))
        .filter_map(|v| {
            v["ingest_source"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| (s, v))
        })
        .collect();
    let mut paths = Vec::new();
    let mut source_pages = BTreeMap::new();
    let mut source_links = vec![Vec::new(); entities.len()];
    let mut edges = Vec::new();
    let mut adjacent = vec![Vec::new(); entities.len()];
    if !dry {
        let mut stmt = db.conn.prepare(&format!(
            "SELECT r.source_id,r.target_id,r.relation_type {VISIBLE_RELATIONS}
             AND (?1 IS NULL OR (r.scope_id=?1 AND r.source_channel=?2
                 AND s.scope_id=?1 AND s.source_channel=?2 AND t.scope_id=?1 AND t.source_channel=?2))
             ORDER BY r.source_id,r.relation_type,r.target_id"
        ))?;
        let mut rows = stmt.query(vault.unzip())?;
        while let Some(row) = rows.next()? {
            let Some(&from) = ids.get(row.get::<_, String>(0)?.as_str()) else {
                continue;
            };
            let Some(&to) = ids.get(row.get::<_, String>(1)?.as_str()) else {
                continue;
            };
            let kind = inline(&row.get::<_, String>(2)?);
            adjacent[from].push(edges.len());
            if from != to {
                adjacent[to].push(edges.len());
            }
            edges.push(Edge { from, to, kind });
        }
    }
    let entity_link = |i: usize| link(&entity_paths[i], &entities[i].label);
    let mut log_entries = String::new();
    for (source, items) in groups {
        let domain = domain(&items, entities);
        let id = short_hash(source);
        let (title, slug) = source_name(source);
        let path = reserve(
            root,
            &mut used,
            format!("sources/{domain}/{slug}"),
            "source_id",
            &id,
        )?;
        paths.push(root.join(&path));
        if dry {
            continue;
        }
        let event = events.get(source).copied();
        let details = event.unwrap_or(&Value::Null);
        let scope = common(&items, entities, "scope_id", "global");
        let channel = common(&items, entities, "source_channel", "rebuild");
        let raw = local_path(source)?.filter(|p| p.is_file());
        let raw = raw.as_ref().and_then(|p| p.to_str()).unwrap_or("");
        let hash = field(
            details,
            "content_hash",
            common(&items, entities, "content_hash", ""),
        );
        let mut page = start(
            &[
                ("page_type", "source"),
                ("domain", domain),
                ("source_id", &id),
                ("source", source),
                ("original_source", source),
                ("raw_path", raw),
                ("content_hash", hash),
                ("scope_id", scope),
                ("source_channel", channel),
                ("updated_at", &time),
            ],
            title,
        );
        let metadata = |value: &str, absent: &str| {
            if value.is_empty() {
                format!("_{absent}_")
            } else {
                format!("`{}`", inline(value))
            }
        };
        let source_display = inline(source);
        writeln!(page,"## Metadata\n\n- **Domain**: {domain}\n- **Source ID**: `{id}`\n- **Source**: `{source_display}`\n- **Original source**: `{source_display}`\n- **Raw path**: {}\n- **Content hash**: {}\n- **Scope**: {}\n- **Source channel**: {}\n- **Updated**: {time}\n\n## Extracted entities\n",metadata(raw,"inline or unavailable"),metadata(hash,"unavailable"),inline(scope),inline(channel))?;
        let source_link = link(&path, title);
        let mut related = BTreeSet::new();
        for &i in &items {
            source_links[i].push(source_link.clone());
            related.extend(adjacent[i].iter().copied());
            let e = &entities[i];
            let (confidence, score) = confidence(e);
            writeln!(
                page,
                "- {} — `{}` (confidence: {confidence}, {score})",
                entity_link(i),
                inline(&e.kind)
            )?;
        }
        writeln!(page, "\n## Extracted relations\n")?;
        bullets(
            &mut page,
            related.iter().map(|&i| edges[i].line(entity_link)),
            "No relations extracted.",
        );
        writeln!(page, "\n## Source excerpt\n")?;
        let excerpt = field(details, "source_text", "").trim();
        if details["wiki_excerpts"] == true && !excerpt.is_empty() {
            let clean = truncate(redact(excerpt), 1200, "\n...")
                .replace("<!--", "&lt;!--")
                .replace("```", "` ` `")
                .replace("[[", "[ [");
            writeln!(page, "```text\n{clean}\n```")?;
        } else {
            writeln!(
                page,
                "_Omitted by default. Use `--wiki-excerpts` to opt in._"
            )?;
        }
        writeln!(page, "\n{END}\n\n## Notes")?;
        publish(paths.last().unwrap(), page)?;
        if event.is_some() {
            writeln!(log_entries,"## [{time}] ingest | {}\n\n- **Source page**: {source_link}\n- **Domain**: {domain}\n- **Scope**: {}\n- **Source channel**: {}\n- **Entities**: {}\n- **Relations**: {}\n",inline(title),inline(scope),inline(channel),items.len(),related.len())?;
        }
        source_pages.insert(path, source_link);
    }
    for (i, e) in entities.iter().enumerate() {
        paths.push(root.join(&entity_paths[i]));
        if dry {
            continue;
        }
        let scope = field(&e.props, "scope_id", "global");
        let channel = field(&e.props, "source_channel", "rebuild");
        let (confidence, score) = confidence(e);
        let mut page = start(
            &[
                ("page_type", "entity"),
                ("entity_id", &e.id),
                ("entity_type", &e.kind),
                ("label", &e.label),
                ("scope_id", scope),
                ("source_channel", channel),
                ("updated_at", &time),
            ],
            &e.label,
        );
        writeln!(page,"## Summary\n\n- **Type**: `{}`\n- **Entity ID**: `{}`\n- **Scope**: {}\n- **Source channel**: {}\n- **Confidence**: {confidence} ({score})\n- **Updated**: {time}\n\n## Properties\n",inline(&e.kind),inline(&e.id),inline(scope),inline(channel))?;
        for (k, v) in e.props.as_object().unwrap() {
            if matches!(k.as_str(), "label" | "conflicts") {
                continue;
            }
            let value = match v {
                Value::String(s) => inline(s),
                _ => inline(&v.to_string()),
            };
            writeln!(page, "- **{}**: `{}`", inline(k), redact(&value))?;
        }
        conflicts::append(&mut page, e)?;
        writeln!(page, "\n## Sources\n")?;
        source_links[i].sort_unstable();
        bullets(&mut page, &source_links[i], "No sources recorded yet.");
        writeln!(page, "\n## Relations\n")?;
        let relations = adjacent[i]
            .iter()
            .map(|&j| edges[j].line(|k| format!("`{}`", inline(&entities[k].id))))
            .collect::<BTreeSet<_>>();
        bullets(&mut page, relations, "No relations recorded yet.");
        writeln!(page, "\n{END}\n\n## Notes")?;
        publish(paths.last().unwrap(), page)?;
    }
    let log = root.join("log.md");
    if !log_entries.is_empty() {
        let mut text = match read_page(&log)? {
            Some(s) if frontmatter(&s).0["page_type"] == "log" => s,
            Some(_) => return Err("refusing to append to unmanaged log.md".into()),
            None => format!(
                "{}# Mnemosyne LLM Wiki Log\n\n",
                header(&[("page_type", "log"), ("updated_at", &time)])
            ),
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&log_entries);
        save(&log, &text)?;
        paths.push(log.clone());
    }
    let index = root.join("index.md");
    check_path(&index)?;
    if !dry {
        let mut page = start(
            &[("page_type", "index"), ("updated_at", &time)],
            "Mnemosyne LLM Wiki Index",
        );
        writeln!(page, "Last updated: {time}\n\n## Entity pages\n")?;
        let mut order: Vec<_> = (0..entities.len()).collect();
        order.sort_unstable_by_key(|&i| &entity_paths[i]);
        bullets(
            &mut page,
            order.into_iter().map(entity_link),
            "No entity pages yet.",
        );
        writeln!(page, "\n## Source pages\n")?;
        bullets(&mut page, source_pages.values(), "No source pages yet.");
        let log_note = if log.is_file() {
            "[[log]] records ingest chronology."
        } else {
            "Log page is created on first ingest event."
        };
        writeln!(page,"\n## Maintenance\n\n- {log_note}\n- Knowledge graph queries remain available through `mnemosyne query`.\n- Raw sources remain outside this wiki and should be treated as source of truth.\n\n{END}")?;
        publish(&index, page)?;
    }
    paths.push(index);
    Ok(paths)
}
