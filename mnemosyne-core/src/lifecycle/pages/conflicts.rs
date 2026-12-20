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
    property: &'a str,
    source: &'a str,
    entry: &'a Value,
    resolution: &'a str,
}
fn entries(e: &Entity) -> Vec<Conflict<'_>> {
    let raw = &e.props["conflicts"];
    let mut out = Vec::new();
    fn collect<'a>(out: &mut Vec<Conflict<'a>>, property: &'a str, entry: &'a Value) {
        let resolution = field(entry, "resolution", "unresolved");
        let resolution = if RESOLUTIONS.contains(&resolution) {
            resolution
        } else {
            "unresolved"
        };
        let property = field(entry, "property_name", field(entry, "property", property));
        let source = field(entry, "source_file", field(entry, "source", "unknown"));
        out.push(Conflict {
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
                        for entry in entries {
                            collect(&mut out, name, entry)
                        }
                    }
                    _ => collect(&mut out, name, value),
                }
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                collect(&mut out, "unknown", entry)
            }
        }
        _ => (),
    }
    out
}

// Python's conflict IDs encode nested values with default json.dumps separators.
fn canonical(v: &Value) -> String {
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
    inline(&if text.chars().nth(200).is_some() {
        truncate(text, 197, "...")
    } else {
        text
    })
}

pub(super) fn append(page: &mut String, e: &Entity) -> Result<()> {
    let mut started = false;
    for Conflict {
        property,
        source,
        entry,
        resolution,
    } in entries(e)
    {
        if resolution != "unresolved" {
            continue;
        }
        if !started {
            writeln!(page,"\n## Potential contradictions\n\n_Needs review: generated deterministically from conflict metadata; this is not an LLM semantic truth judgment._\n")?;
            started = true;
        }
        let (old, new) = if entry.is_object() {
            (&entry["existing"], &entry["incoming"])
        } else {
            (&e.props[property], entry)
        };
        let source_id = match field(entry, "source_id", "") {
            "" if source != "unknown" => short_hash(source),
            "" => "unknown".into(),
            id => id.to_owned(),
        };
        let detected = field(entry, "detected_at", field(entry, "seen_at", "unknown"));
        let key = json!({"entity_id":e.id,"property_name":property,"source_file":source,"source_id":source_id,"detected_at":detected,"existing":canonical(old),"incoming":canonical(new)});
        writeln!(page,"- **Needs review** `c_{}`: `{}` has conflicting values; existing `{}` vs incoming `{}`. Source: `{}` (`{}`); detected: `{}`; resolution: `unresolved`.",short_hash(&key.to_string()),inline(property),display(old),display(new),inline(&redact(source)),inline(&source_id),inline(detected))?;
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
