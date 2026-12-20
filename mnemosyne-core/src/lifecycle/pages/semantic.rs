//! Offline review suggestions only. Evidence never becomes a graph update.
use super::*;
use std::{cell::OnceCell, fmt::Write as _, io::Read};

const SCHEMA: &str = "mnemosyne.semantic_contradiction_candidates.v1";

fn key(s: &str) -> String {
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\W+").unwrap());
    SEPARATORS
        .replace_all(&s.to_lowercase(), "_")
        .trim_matches('_')
        .to_owned()
}

fn verdict(kind: &str, left: &str, right: &str) -> Option<(f64, &'static str, &'static str)> {
    static DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b\d{4}-\d{2}-\d{2}\b|\b\d{1,2}/\d{1,2}/\d{2,4}\b").unwrap());
    if left == right {
        return None;
    }
    let pair = if left < right {
        (left, right)
    } else {
        (right, left)
    };
    match kind {
        "status" if matches!(pair, ("active","inactive") | ("closed","open") | ("completed","pending") | ("done","pending") | ("approved","rejected") | ("current","former") | ("disabled","enabled") | ("no","yes") | ("false","true")) => Some((0.78,
            "review candidate only; rule matched incompatible status words",
            "Two same-subject records contain status words that are usually mutually exclusive.")),
        "date" if DATE.is_match(left) && DATE.is_match(right) => Some((0.56,
            "low confidence; dates may refer to different events or revisions",
            "Two same-subject records use the same date-like property with different values.")),
        "responsibility" => Some((0.52, "low confidence; multiple owners or roles may be valid",
            "Two same-subject records assign different responsibility-like values.")),
        _ => None,
    }
}

fn raw_excerpt(source: &str, needle: &str) -> Option<String> {
    let path = local_path(source).ok()??;
    check_path(&path).ok()?;
    if !path.is_file() || needle.len() > 1024 {
        return None;
    }
    // A graph-provided filename alone is not evidence. Require a matching claim in bounded local text.
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = redact(&String::from_utf8_lossy(&bytes));
    let found = Regex::new(&format!("(?i){}", regex::escape(needle)))
        .ok()?
        .find(&text)?;
    let start = text[..found.start()]
        .char_indices()
        .rev()
        .nth(119)
        .map_or(0, |(i, _)| i);
    let end = text[found.end()..]
        .char_indices()
        .nth(120)
        .map_or(text.len(), |(i, _)| found.end() + i);
    let excerpt = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(if excerpt.chars().nth(300).is_some() {
        truncate(excerpt, 297, "...")
    } else {
        excerpt
    })
}

struct Claim<'a> {
    entity: &'a Entity,
    property: &'a str,
    value: String,
    evidence: OnceCell<Value>,
}
impl Claim<'_> {
    fn evidence(&self, raw: bool) -> &Value {
        self.evidence.get_or_init(|| {
            let e = self.entity;
            let source = field(&e.props,"source_file","graph://unknown");
            let (excerpt, kind) = match raw.then(|| raw_excerpt(source,&self.value)).flatten() {
                Some(s) => (s,"raw-source-redacted"),
                None => {
                    let s = redact(&conflicts::canonical(&e.props[self.property]));
                    (if s.chars().nth(240).is_some() {truncate(s,237,"...")} else {s},"property-value-redacted")
                }
            };
            json!({"entity_id":e.id,"entity_label":redact(&e.label),"entity_type":e.kind,
                "source_file":redact(source),"source_id":short_hash(source),"property_name":self.property,
                "excerpt":excerpt,"excerpt_kind":kind})
        })
    }
}

pub(super) fn discover(
    root: &Path,
    entities: &[Entity],
    args: &Value,
    write: bool,
) -> Result<Value> {
    let raw = args["include_raw_excerpts"] == true;
    let stamp = now();
    let mut groups = BTreeMap::new();
    for e in entities {
        for (property, v) in e.props.as_object().unwrap() {
            let kind = match key(property).as_str() {
                "status" | "state" | "stage" | "lifecycle" => "status",
                "date" | "due_date" | "deadline" | "start_date" | "end_date" => "date",
                "owner" | "assignee" | "responsible" | "role" => "responsibility",
                _ => continue,
            };
            if v.is_null() {
                continue;
            }
            let value = v
                .as_str()
                .map_or_else(
                    || conflicts::canonical(v),
                    |s| s.split_whitespace().collect::<Vec<_>>().join(" "),
                )
                .to_lowercase();
            if value.is_empty() {
                continue;
            }
            let group = (
                key(&e.label),
                key(&e.kind),
                e.props["scope_id"].as_str(),
                kind,
            );
            groups.entry(group).or_insert_with(Vec::new).push(Claim {
                entity: e,
                property,
                value,
                evidence: OnceCell::new(),
            });
        }
    }
    let mut candidates = Vec::new();
    let mut counts = BTreeMap::new();
    let mut seen = HashSet::new();
    for ((_, _, _, kind), claims) in groups {
        for (i, left) in claims.iter().enumerate() {
            for right in &claims[i + 1..] {
                let subject = left.entity;
                if subject.id == right.entity.id {
                    continue;
                }
                let Some((confidence, uncertainty, rationale)) =
                    verdict(kind, &left.value, &right.value)
                else {
                    continue;
                };
                let evidence = [left.evidence(raw), right.evidence(raw)];
                let identity = json!({"subject_label":subject.label,"subject_type":subject.kind,"claim_type":kind,
                    "evidence":evidence.map(|v|json!({"entity_id":v["entity_id"],"property_name":v["property_name"],"excerpt":v["excerpt"]}))});
                let id = format!("sem_{}", short_hash(&identity.to_string()));
                if !seen.insert(id.clone()) {
                    continue;
                }
                *counts.entry(kind).or_insert(0usize) += 1;
                candidates.push(json!({"candidate_id":id,"subject_label":redact(&subject.label),"subject_type":subject.kind,
                    "claim_type":kind,"detector":"local-heuristic-v1","processing_mode":"local-offline","remote_model":false,
                    "confidence":confidence,"uncertainty":uncertainty,"rationale":rationale,"generated_at":stamp,
                    "status":"candidate","evidence":evidence}));
            }
        }
    }
    candidates.sort_unstable_by(|a, b| {
        compare_fields(a, b, &["subject_label", "claim_type", "candidate_id"])
    });
    let mut payload = json!({"schema":SCHEMA,"wiki_root":root,"generated_at":stamp,"processing_mode":"local-offline",
        "remote_model":false,"detector":"local-heuristic-v1","candidate_wording":"review candidates only; not truth judgments",
        "excerpt_policy":"redacted bounded property excerpts; raw source excerpts only with explicit opt-in",
        "persisted":write,"paths":[],"count":candidates.len(),"open_count":candidates.len(),"by_claim_type":counts});
    payload["candidates"] = Value::Array(candidates);
    if write {
        let _lock = Lock::acquire(root, "write_semantic_contradictions", args)?;
        let json_path = root.join("review/semantic-contradictions.json");
        let md_path = json_path.with_extension("md");
        if let Some(previous) = read_page(&json_path)? {
            if parse(&previous)?["schema"] != SCHEMA {
                return Err("refusing to replace unmanaged review JSON".into());
            }
        }
        payload["paths"] = json!([json_path, md_path]);
        publish(&md_path, render(&payload)?)?;
        save(
            &json_path,
            &(serde_json::to_string_pretty(&payload)? + "\n"),
        )?;
    }
    Ok(payload)
}

fn render(payload: &Value) -> Result<String> {
    let mut page = header(&[
        ("page_type", "semantic_contradiction_review"),
        ("schema", SCHEMA),
        ("processing_mode", "local-offline"),
        ("remote_model", "false"),
        ("updated_at", field(payload, "generated_at", "")),
    ]);
    writeln!(page,"# Semantic contradiction review candidates\n\n{START}\n\n## Safety boundary\n\n\
        - These are opt-in local heuristic review candidates, not truth judgments.\n\
        - Deterministic graph conflict metadata remains separate from this review list.\n\
        - No graph facts are merged, deleted, or resolved by this page.\n\
        - Remote model calls are disabled for this implementation.\n\n\
        ## Summary\n\n- **Schema**: `{SCHEMA}`\n- **Processing mode**: `local-offline`\n- **Remote model**: `False`\n- **Candidates**: `{}`\n\n## Candidates\n",payload["count"])?;
    let items = payload["candidates"].as_array().unwrap();
    let safe = |v: &Value, k: &str| inline(field(v, k, "")).replace('`', "'");
    for item in items {
        writeln!(page,"### {}\n\n- **Subject**: {} (`{}`)\n- **Claim type**: `{}`\n- **Confidence**: `{}`\n- **Uncertainty**: {}\n- **Rationale**: {}\n- **Status**: candidate\n\nEvidence:",safe(item,"candidate_id"),safe(item,"subject_label"),safe(item,"subject_type"),safe(item,"claim_type"),item["confidence"],safe(item,"uncertainty"),safe(item,"rationale"))?;
        for ev in item["evidence"].as_array().unwrap() {
            writeln!(
                page,
                "- `{}` `{}` source=`{}` excerpt=`{}`",
                safe(ev, "entity_id"),
                safe(ev, "property_name"),
                safe(ev, "source_file"),
                safe(ev, "excerpt")
            )?;
        }
        page.push('\n');
    }
    if items.is_empty() {
        page.push_str("- _No candidates detected._\n");
    }
    writeln!(page, "\n{END}\n\n## Review notes")?;
    Ok(page)
}
