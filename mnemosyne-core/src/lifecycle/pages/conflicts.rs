use super::*;
use std::fmt::Write as _;

const RESOLUTIONS: [&str; 5] = [
    "unresolved",
    "accepted_existing",
    "accepted_incoming",
    "superseded",
    "ambiguous",
];

struct Conflict<'a> {
    key: Option<&'a str>,
    index: Option<usize>,
    property: &'a str,
    source: &'a str,
    entry: &'a Value,
    resolution: &'a str,
}
fn entries(e: &Entity) -> Vec<Conflict<'_>> {
    let raw = &e.props["conflicts"];
    let mut out = Vec::new();
    fn collect<'a>(
        out: &mut Vec<Conflict<'a>>,
        key: Option<&'a str>,
        index: Option<usize>,
        entry: &'a Value,
    ) {
        let property = key.filter(|k| !k.is_empty()).unwrap_or("unknown");
        let resolution = field(entry, "resolution", "unresolved");
        let resolution = if RESOLUTIONS.contains(&resolution) {
            resolution
        } else {
            "unresolved"
        };
        let property = field(entry, "property_name", field(entry, "property", property));
        let source = field(entry, "source_file", field(entry, "source", "unknown"));
        out.push(Conflict {
            key,
            index,
            property,
            source,
            entry,
            resolution,
        });
    }
    match raw {
        Value::Object(fields) => {
            for (name, value) in fields {
                match value {
                    Value::Array(entries) => {
                        for (i, entry) in entries.iter().enumerate() {
                            collect(&mut out, Some(name), Some(i), entry)
                        }
                    }
                    _ => collect(&mut out, Some(name), None, value),
                }
            }
        }
        Value::Array(entries) => {
            for (i, entry) in entries.iter().enumerate() {
                collect(&mut out, None, Some(i), entry)
            }
        }
        _ => (),
    }
    out
}

// Python's conflict IDs encode nested values with default json.dumps separators.
pub(super) fn canonical(v: &Value) -> String {
    match v {
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", json!(k), canonical(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => v.to_string(),
    }
}
fn display(v: &Value) -> String {
    let text = redact(&v.as_str().map_or_else(|| canonical(v), str::to_owned)).replace('\n', "\\n");
    if text.chars().nth(200).is_some() {
        truncate(text, 197, "...")
    } else {
        text
    }
}

impl Conflict<'_> {
    fn values<'a>(&'a self, e: &'a Entity) -> (&'a Value, &'a Value) {
        if self.entry.is_object() {
            (&self.entry["existing"], &self.entry["incoming"])
        } else {
            (&e.props[self.property], self.entry)
        }
    }

    fn source_id(&self) -> String {
        match field(self.entry, "source_id", "") {
            "" if self.source != "unknown" => short_hash(self.source),
            "" => "unknown".into(),
            id => id.to_owned(),
        }
    }

    fn detected(&self) -> &str {
        field(
            self.entry,
            "detected_at",
            field(self.entry, "seen_at", "unknown"),
        )
    }

    fn id(&self, e: &Entity) -> String {
        let (old, new) = self.values(e);
        let key = json!({"entity_id":e.id,"property_name":self.property,"source_file":self.source,
             "source_id":self.source_id(),"detected_at":self.detected(),"existing":canonical(old),"incoming":canonical(new)});
        format!("c_{}", short_hash(&key.to_string()))
    }

    fn item(&self, e: &Entity, id: &str) -> Value {
        let (old, new) = self.values(e);
        json!({"conflict_id":id,"entity_id":e.id,"entity_label":redact(&e.label),
             "property_name":self.property,"existing":display(old),"incoming":display(new),
             "source_file":redact(self.source),"source_id":self.source_id(),"detected_at":self.detected(),
             "resolution":self.resolution,"reviewer":redact(field(self.entry,"reviewer","")),
             "review_note":redact(field(self.entry,"review_note",field(self.entry,"note",""))),
             "reviewed_at":field(self.entry,"reviewed_at","")})
    }
}

pub(super) fn list(root: &Path, entities: &[Entity], all: bool) -> Value {
    let mut items = Vec::new();
    for e in entities {
        for c in entries(e) {
            if all || c.resolution == "unresolved" {
                items.push(c.item(e, &c.id(e)));
            }
        }
    }
    items.sort_by(|a, b| {
        compare_fields(
            a,
            b,
            &[
                "entity_label",
                "property_name",
                "source_file",
                "detected_at",
                "resolution",
                "incoming",
            ],
        )
    });
    let mut result = json!({"wiki_root":root,"include_resolved":all,"count":items.len()});
    result["items"] = Value::Array(items);
    result
}

pub(super) fn resolve(db: &Db<'_>, args: &Value, dry: bool) -> Result<Value> {
    use rusqlite::{Transaction, TransactionBehavior};
    let id = text(args, "conflict_id")?;
    let resolution = text(args, "resolution")?;
    if !RESOLUTIONS.contains(&resolution) {
        return Err("unsupported resolution".into());
    }
    let tx = Transaction::new_unchecked(
        db.conn,
        if dry {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        },
    )?;
    for e in entities(db)? {
        let conflicts = entries(&e);
        let mut matches = conflicts.iter().filter(|c| c.id(&e) == id);
        let Some(c) = matches.next() else { continue };
        if matches.next().is_some() {
            return Err("ambiguous conflict ID".into());
        }
        let before = c.item(&e, id);
        // The page view overlays scope/channel; never persist that view as graph properties.
        let raw: String = db.conn.query_row(
            "SELECT properties FROM entities WHERE id=?",
            [&e.id],
            |row| row.get(0),
        )?;
        let mut props = parse(&raw)?;
        let mut entry = &mut props["conflicts"];
        if let Some(key) = c.key {
            entry = &mut entry[key];
        }
        if let Some(i) = c.index {
            entry = &mut entry[i];
        }
        if !entry.is_object() {
            let (old, new) = c.values(&e);
            *entry = json!({"existing":old,"incoming":new,"source_file":c.source,"source_id":c.source_id(),"detected_at":c.detected()});
        }
        let stamp = now();
        entry["resolution"] = json!(resolution);
        entry["reviewed_at"] = json!(stamp);
        for (arg, key) in [("note", "review_note"), ("reviewer", "reviewer")] {
            if !args[arg].is_null() {
                entry[key] = json!(args[arg].as_str().ok_or("review metadata must be text")?);
            }
        }
        let updated = Conflict {
            entry,
            resolution,
            ..*c
        };
        let after = updated.item(&e, id);
        if !dry {
            graph_write::Record {
                id: e.id.clone(),
                fields: graph_write::Fields::Entity(e.kind, e.label),
                create: false,
                properties: encode(&props)?,
                stamp,
                scope_id: None,
                channel: None,
                content_hash: None,
                skip_unchanged: false,
            }
            .write(db)?;
            tx.commit()?;
        }
        return Ok(
            json!({"ok":true,"dry_run":dry,"updated":!dry,"conflict_id":id,
             "entity_id":e.id,"resolution":resolution,"before":before,"after":after,"rebuild_required":!dry}),
        );
    }
    Err(format!("Conflict not found: {id}").into())
}

pub(super) fn append(page: &mut String, e: &Entity) -> Result<()> {
    let mut started = false;
    for c in entries(e) {
        if c.resolution != "unresolved" {
            continue;
        }
        if !started {
            writeln!(page,"\n## Potential contradictions\n\n_Needs review: generated deterministically from conflict metadata; this is not an LLM semantic truth judgment._\n")?;
            started = true;
        }
        let (old, new) = c.values(e);
        writeln!(page,"- **Needs review** `{}`: `{}` has conflicting values; existing `{}` vs incoming `{}`. Source: `{}` (`{}`); detected: `{}`; resolution: `unresolved`.",c.id(e),inline(c.property),inline(&display(old)),inline(&display(new)),inline(&redact(c.source)),inline(&c.source_id()),inline(c.detected()))?;
    }
    Ok(())
}

pub(super) fn stats(entities: &[Entity], warnings: &mut Vec<Value>, exists: bool) -> Value {
    let mut counts = BTreeMap::from(RESOLUTIONS.map(|s| (s, 0usize)));
    let mut total = 0;
    let mut by_entity = json!({});
    for e in entities {
        let conflicts = entries(e);
        let n = conflicts.len();
        if n == 0 {
            continue;
        }
        total += n;
        let mut unresolved = 0;
        for item in conflicts {
            *counts.get_mut(item.resolution).unwrap() += 1;
            if item.resolution == "unresolved" {
                unresolved += 1;
                if exists {
                    warnings.push(json!({"severity":"warning","code":"unresolved-contradiction","path":format!("entity:{}",e.id),"message":format!("Potential contradiction needs review for {} property '{}'; source={}; generated from conflict metadata only",e.label,item.property,redact(item.source))}));
                }
            }
        }
        by_entity[&e.id] =
            json!({"label":e.label,"total":n,"unresolved":unresolved,"resolved":n-unresolved});
    }
    let unresolved = counts["unresolved"];
    json!({"total":total,"unresolved":unresolved,"resolved":total-unresolved,"resolution_counts":counts,"by_entity":by_entity})
}
