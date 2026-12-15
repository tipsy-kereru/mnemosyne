use super::*;
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

fn lookup(db: &Db<'_>, id: &str) -> WriteResult<Option<Value>> {
    db.one(
        "SELECT source_id,revision,source_version,content_hash,extractor_version,ontology_version,
                location,kind,scope_id,source_channel,applied_revision,applied_digest
         FROM lifecycle_sources WHERE source_id=?",
        (id,),
    )
}

fn origin<'a>(db: &Db<'_>, obj: &'a Value, channel: &str) -> WriteResult<Option<&'a str>> {
    if db.isolated(channel) {
        return Err(invalid(
            "isolated source channel cannot enter lifecycle graph",
        ));
    }
    let scope = match &obj["scope_id"] {
        Value::Null => None,
        Value::String(id) if !id.is_empty() => Some(id.as_str()),
        _ => return Err(invalid("scope_id must be null or a nonempty string")),
    };
    db.validate_scope(scope)?;
    Ok(scope)
}

pub(super) fn source(db: &Db<'_>, id: &str) -> WriteResult<Value> {
    let row = lookup(db, id)?.ok_or_else(|| invalid("unknown source_id"))?;
    origin(db, &row, text(&row, "source_channel")?)?;
    Ok(row)
}

fn revision(obj: &Value) -> WriteResult<i64> {
    obj["revision"]
        .as_i64()
        .filter(|r| *r > 0)
        .ok_or_else(|| invalid("revision must be a positive authoritative integer"))
}

fn token(obj: &Value) -> WriteResult<(i64, &str, &str, &str, &str)> {
    Ok((
        revision(obj)?,
        text(obj, "source_version")?,
        text(obj, "content_hash")?,
        text(obj, "extractor_version")?,
        text(obj, "ontology_version")?,
    ))
}

pub(super) fn observe(db: &Db<'_>, req: &Value) -> WriteResult<Value> {
    let sid = text(req, "source_id")?;
    if sid.starts_with("legacy:") {
        return Err(invalid(
            "legacy: is reserved for unattributed migration evidence",
        ));
    }
    let current = token(req)?;
    let (rev, version, hash, extractor, ontology) = current;
    let location = text(req, "location")?;
    let kind = text(req, "kind")?;
    let channel = text(req, "source_channel")?;
    let scope = origin(db, req, channel)?;
    let timestamp = now();
    if let Some(prior) = lookup(db, sid)? {
        if prior["kind"] != kind
            || prior["scope_id"] != req["scope_id"]
            || prior["source_channel"] != channel
        {
            return Err(invalid("source identity scope/kind/channel cannot change"));
        }
        let previous = token(&prior)?;
        if rev < previous.0 {
            return Err(invalid("stale source observation"));
        }
        if rev == previous.0 {
            if current != previous || prior["location"] != location {
                return Err(invalid("same revision has different metadata"));
            }
            return Ok(json!({"status":"duplicate", "source_id":sid}));
        }
        db.write_one(
            "UPDATE lifecycle_sources SET revision=?,source_version=?,content_hash=?,
             extractor_version=?,ontology_version=?,location=?,state='pending',updated_at=?
             WHERE source_id=?",
            (
                rev,
                version,
                hash,
                extractor,
                ontology,
                location,
                timestamp.as_str(),
                sid,
            ),
        )?;
    } else {
        db.write_one(
            "INSERT INTO lifecycle_sources
             (source_id,revision,source_version,content_hash,extractor_version,ontology_version,
              location,kind,scope_id,source_channel,state,updated_at)
             VALUES (?,?,?,?,?,?,?,?,?,?,'pending',?)",
            (
                sid,
                rev,
                version,
                hash,
                extractor,
                ontology,
                location,
                kind,
                scope,
                channel,
                timestamp.as_str(),
            ),
        )?;
    }
    let mut version_token = json!({
        "revision":rev, "source_version":version, "content_hash":hash,
        "extractor_version":extractor, "ontology_version":ontology
    });
    // A version without this field is a complete snapshot. Deltas retire before adding.
    if req["action"] == "replace" && req.get("retired").is_some() {
        version_token["retired"] = req["retired"].clone();
    }
    let encoded = encode(&version_token)?;
    db.write_one(
        "INSERT INTO lifecycle_versions (source_id,revision,token,state,observed_at)
         VALUES (?,?,?,'pending',?)",
        (sid, rev, encoded, timestamp),
    )?;
    db.bump(false)?;
    Ok(json!({"status":"observed", "source_id":sid}))
}

pub(super) fn fence(db: &Db<'_>, req: &Value) -> WriteResult<Value> {
    let row = source(db, text(req, "source_id")?)?;
    if token(req)? != token(&row)? {
        return Err(invalid(
            "stale extraction: source or processing rules changed",
        ));
    }
    if !req["checkpoint"].is_object() {
        return Err(invalid("checkpoint must be an object"));
    }
    Ok(row)
}

fn payload(item: &Value, kind: &str) -> WriteResult<Box<RawValue>> {
    let keys: &[&str] = if kind == "entity" {
        &["id", "type", "name"]
    } else {
        &["id", "source_id", "target_id", "relation_type"]
    };
    // Canonical key order without cloning nested JSON from the request.
    let mut result = BTreeMap::new();
    for &key in keys {
        text(item, key)?;
        result.insert(key, &item[key]);
    }
    let empty = json!({});
    let properties = item.get("properties").unwrap_or(&empty);
    if !properties
        .as_object()
        .is_some_and(|props| !RESERVED.iter().any(|&k| props.contains_key(k)))
    {
        return Err(invalid("invalid properties or reserved provenance field"));
    }
    result.insert("properties", properties);
    for (key, limit) in [("locator", 512), ("excerpt", 1200)] {
        if let Some(value) = item.get(key) {
            if !value
                .as_str()
                .is_some_and(|s| s.chars().nth(limit).is_none())
            {
                return Err(invalid(format!("{key} exceeds evidence limit")));
            }
            result.insert(key, value);
        }
    }
    serde_json::value::to_raw_value(&result).map_err(|e| invalid(e.to_string()))
}

// Local scans can contain hundreds of thousands of claims. Keep the validated
// bytes destined for SQLite, not the JSON object trees used to construct them.
#[derive(Clone)]
pub(super) struct Claim {
    pub id: Box<str>,
    data: Box<RawValue>,
    original: Option<Box<RawValue>>,
    endpoints: Option<Box<[Box<str>; 2]>>,
}

impl Claim {
    pub fn entity(item: Value) -> WriteResult<Self> {
        Self::new(item, "entity")
    }

    pub fn relation(item: Value) -> WriteResult<Self> {
        Self::new(item, "relation")
    }

    fn new(mut item: Value, kind: &str) -> WriteResult<Self> {
        let data = payload(&item, kind)?;
        // The job digest distinguishes omitted properties from an explicit {}.
        let original = if item.get("properties").is_none() {
            Some(serde_json::value::to_raw_value(&item).map_err(|e| invalid(e.to_string()))?)
        } else {
            None
        };
        let mut take = |key: &str| match item[key].take() {
            Value::String(s) => s.into_boxed_str(),
            _ => unreachable!("validated evidence field"),
        };
        Ok(Self {
            id: take("id"),
            data,
            original,
            endpoints: (kind == "relation")
                .then(|| Box::new([take("source_id"), take("target_id")])),
        })
    }
}

impl serde::Serialize for Claim {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.original
            .as_ref()
            .unwrap_or(&self.data)
            .serialize(serializer)
    }
}

impl PartialEq for Claim {
    fn eq(&self, other: &Self) -> bool {
        self.data.get() == other.data.get()
    }
}

pub(super) enum Replacement {
    Full,
    ApprovedNote,
    Local([Vec<Claim>; 2]),
}

// Keep the sorted keys and ordered triples of the original applied digest. The JSON
// stored in SQLite is also the raw third element, not a second in-memory object tree.
#[derive(serde::Serialize)]
struct Applied<'a> {
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<&'a Value>,
    note_text: Option<&'a str>,
    payloads: Vec<(&'static str, &'a str, Cow<'a, RawValue>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retired: Option<&'a Value>,
}

pub(super) fn replace(db: &Db<'_>, req: &Value, mode: Replacement) -> WriteResult<Value> {
    let row = fence(db, req)?;
    let delta = matches!(mode, Replacement::Local(_)) && req.get("retired").is_some();
    if !delta && req["complete"] != true {
        return Err(invalid(
            "only complete, validated extraction may replace evidence",
        ));
    }
    let sid = text(&row, "source_id")?;
    let rev = revision(&row)?;
    let scope = row["scope_id"].as_str();
    let applied = row["applied_revision"] == rev;
    if delta {
        if row["kind"] != "local-code-project" || row["applied_revision"] != rev - 1 {
            return Err(invalid("project delta requires its applied base revision"));
        }
        projection::track_retirements(db)?;
        let retired = req["retired"]
            .as_array()
            .ok_or_else(|| invalid("missing project retirements"))?;
        // Unary + excludes the source-only index from both target probes. A project can
        // have millions of active rows for a single source; both operands are text.
        if !retired.is_empty() {
            let mut deactivate = db.conn.prepare_cached(
                "UPDATE lifecycle_evidence SET active=0 WHERE active=1 AND kind=? AND target_id=? AND +source_id=?",
            )?;
            for key in retired {
                if deactivate.execute((key[0].as_str(), key[1].as_str(), sid))? != 1 {
                    return Err(invalid("project evidence differs from its checkpoint"));
                }
            }
        }
    }
    let retained = |kind: &str, id: &str| -> WriteResult<bool> {
        Ok(delta && db.conn.prepare_cached(
            "SELECT 1 FROM lifecycle_evidence WHERE active=1 AND kind=? AND target_id=? AND +source_id=?",
        )?.exists((kind,id,sid))?)
    };
    let counts = match &mode {
        Replacement::Local(groups) => [groups[0].len(), groups[1].len()],
        _ => ["entities", "relations"].map(|key| req[key].as_array().map_or(0, Vec::len)),
    };
    let mut entity_ids = HashSet::new();
    let mut payloads = Vec::with_capacity(counts.iter().sum());
    for (index, (kind, key)) in [("entity", "entities"), ("relation", "relations")]
        .into_iter()
        .enumerate()
    {
        let mut seen = HashSet::with_capacity(counts[index]);
        let mut add = |id, raw, endpoints: Option<[&str; 2]>| {
            for endpoint in endpoints.into_iter().flatten() {
                if !entity_ids.contains(endpoint) && !retained("entity", endpoint)? {
                    return Err(invalid(
                        "relation endpoint missing from complete source evidence",
                    ));
                }
            }
            if !seen.insert(id) {
                return Err(invalid("duplicate target in evidence set"));
            }
            if retained(kind, id)? {
                return Err(invalid("project evidence already active"));
            }
            db.enroll(kind, id, scope)?;
            payloads.push((kind, id, raw));
            Ok(())
        };
        match &mode {
            Replacement::Local(groups) => {
                for claim in &groups[index] {
                    let endpoints = claim
                        .endpoints
                        .as_ref()
                        .map(|ids| [ids[0].as_ref(), ids[1].as_ref()]);
                    add(
                        claim.id.as_ref(),
                        Cow::Borrowed(claim.data.as_ref()),
                        endpoints,
                    )?;
                }
            }
            _ => {
                let items = req[key]
                    .as_array()
                    .ok_or_else(|| invalid(format!("{kind}s must be a complete array")))?;
                for item in items {
                    if !item.is_object() {
                        return Err(invalid("evidence item must be an object"));
                    }
                    let raw = payload(item, kind)?;
                    let endpoints = if kind == "relation" {
                        Some([text(item, "source_id")?, text(item, "target_id")?])
                    } else {
                        None
                    };
                    add(text(item, "id")?, Cow::Owned(raw), endpoints)?;
                }
            }
        }
        if kind == "entity" {
            entity_ids = seen;
        }
    }
    let note = req["note_text"].as_str();
    let user_note = row["kind"] == "user-note";
    if user_note {
        if !note.is_some_and(|s| !s.trim().is_empty()) {
            return Err(invalid("user-note requires canonical note_text"));
        }
    } else if !req["note_text"].is_null() {
        return Err(invalid(
            "external source full text is not stored as a user note",
        ));
    }
    let input = Applied {
        action: "replace",
        base: delta.then(|| &row["applied_digest"]),
        note_text: note,
        payloads,
        retired: delta.then(|| &req["retired"]),
    };
    let hash = digest(&input)?;
    if applied {
        if row["applied_digest"] != hash {
            return Err(invalid(
                "applied revision cannot be rewritten with different evidence",
            ));
        }
        return Ok(json!({"status":"duplicate", "source_id":sid}));
    }
    if user_note && !row["applied_revision"].is_null() && !matches!(mode, Replacement::ApprovedNote)
    {
        return Err(invalid(
            "user-note revision requires a bound revise-note approval",
        ));
    }
    if !delta {
        db.exec(
            "UPDATE lifecycle_evidence SET active=0 WHERE source_id=? AND active=1",
            (sid,),
        )?;
    }
    let entities = entity_ids.len();
    let relations = input.payloads.len() - entities;
    drop(entity_ids);
    if !input.payloads.is_empty() {
        let mut stmt = db
            .conn
            .prepare_cached("INSERT INTO lifecycle_evidence VALUES (?,?,?,?,?,1)")?;
        for (kind, id, data) in input.payloads {
            if stmt.execute((sid, rev, kind, id, data.get()))? != 1 {
                return Err(invalid("incomplete lifecycle batch"));
            }
        }
    }
    let initial = (matches!(mode, Replacement::Local(_))
        && rev == 1
        && !delta
        && entities + relations >= 1024)
        .then_some(projection::Initial {
            source: sid,
            entities,
            relations,
        });
    drop(mode);
    finish(
        db,
        sid,
        rev,
        &hash,
        &req["checkpoint"],
        "applied",
        req["note_text"].as_str(),
    )?;
    let review = projection::project(db, initial)?;
    Ok(json!({
        "status": if review { "review" } else { "applied" }, "source_id":sid,
        "entities":entities, "relations":relations
    }))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub(super) fn delete(db: &Db<'_>, req: &Value) -> WriteResult<Value> {
    let row = fence(db, req)?;
    if row["kind"] == "user-note" {
        return Err(invalid(
            "user-authored notes use approved archive/exclude, not source deletion",
        ));
    }
    let proof = &req["deletion"];
    if req.get("deletion").is_some() && !proof.is_object() {
        return Err(invalid("deletion requires confirmation"));
    }
    if proof["kind"] == "reconciliation" {
        if proof["complete"] != true || !truthy(&proof["scope"]) || !truthy(&proof["boundary"]) {
            return Err(invalid(
                "incomplete or unbounded reconciliation is not deletion",
            ));
        }
        if proof["scope"] != row["scope_id"] {
            return Err(invalid("reconciliation scope differs from source"));
        }
    } else if proof["kind"] != "explicit" {
        return Err(invalid(
            "deletion requires an explicit signal or complete reconciliation",
        ));
    }
    let sid = text(&row, "source_id")?;
    let rev = revision(&row)?;
    let hash = digest(&json!({"action":"delete", "deletion":proof}))?;
    if row["applied_revision"] == rev {
        if row["applied_digest"] != hash {
            return Err(invalid("deletion needs a new source revision"));
        }
        return Ok(json!({"status":"duplicate", "source_id":sid}));
    }
    db.exec(
        "UPDATE lifecycle_evidence SET active=0 WHERE source_id=? AND active=1",
        (sid,),
    )?;
    finish(db, sid, rev, &hash, &req["checkpoint"], "deleted", None)?;
    projection::project(db, None)?;
    Ok(json!({"status":"applied", "source_id":sid}))
}

fn finish(
    db: &Db<'_>,
    sid: &str,
    rev: i64,
    hash: &str,
    checkpoint: &Value,
    state: &str,
    note: Option<&str>,
) -> WriteResult<()> {
    let timestamp = now();
    db.write_one(
        "UPDATE lifecycle_sources SET applied_revision=?,applied_digest=?,state=?,
         checkpoint=?,note_text=?,updated_at=? WHERE source_id=?",
        (
            rev,
            hash,
            state,
            encode(checkpoint)?,
            note,
            timestamp.as_str(),
            sid,
        ),
    )?;
    db.write_one(
        "UPDATE lifecycle_versions SET state=?,applied_at=?,
         note_text=(SELECT note_text FROM lifecycle_sources WHERE source_id=?)
         WHERE source_id=? AND revision=?",
        (state, timestamp, sid, sid, rev),
    )?;
    db.bump(true)?;
    Ok(())
}
