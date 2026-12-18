use super::*;
use serde_json::value::RawValue;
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

fn version_token(req: &Value, base: Option<&Value>) -> WriteResult<String> {
    let retired = req.get("retired").filter(|_| req["action"] == "replace");
    // A project delta already has its revision in the key and its version in the hash.
    if let Some(retired) = retired.filter(|_| req["source_version"] == req["content_hash"]) {
        #[derive(serde::Serialize)]
        struct DeltaToken<'a> {
            content_hash: &'a Value,
            retired: &'a Value,
            #[serde(skip_serializing_if = "Option::is_none")]
            versions: Option<[&'a Value; 2]>,
        }
        // The fenced preceding revision carries unchanged processing versions.
        let inherited = base.is_some_and(|row| {
            row["extractor_version"] == req["extractor_version"]
                && row["ontology_version"] == req["ontology_version"]
        });
        return encode(&DeltaToken {
            content_hash: &req["content_hash"],
            retired,
            versions: (!inherited).then_some([&req["extractor_version"], &req["ontology_version"]]),
        });
    }
    let mut fields = BTreeMap::from([
        ("revision", &req["revision"]),
        ("source_version", &req["source_version"]),
        ("content_hash", &req["content_hash"]),
        ("extractor_version", &req["extractor_version"]),
        ("ontology_version", &req["ontology_version"]),
    ]);
    // Absence means a complete snapshot; even an empty retirement list is a delta.
    if let Some(retired) = retired {
        fields.insert("retired", retired);
    }
    encode(&fields)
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
    db.write_one(
        "INSERT INTO lifecycle_versions (source_id,revision,token,state,observed_at)
         VALUES (?,?,?,'pending',?)",
        (sid, rev, version_token(req, None)?, timestamp),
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
    validate_checkpoint(req)?;
    Ok(row)
}

fn validate_checkpoint(req: &Value) -> WriteResult<()> {
    if !req["checkpoint"].is_object() {
        return Err(invalid("checkpoint must be an object"));
    }
    Ok(())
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
    data: Box<RawValue>,
    request: RequestShape,
    id: std::ops::Range<usize>,
    sort_key: u64,
}

// The job digest distinguishes omitted properties from an explicit {}.
// Keep the shape, not a second copy of every unresolved reference.
#[derive(Clone, Copy)]
enum RequestShape {
    Complete,
    BareEntity,
    BareRelation,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct BareRelation<'a> {
    id: &'a str,
    relation_type: &'a str,
    source_id: &'a str,
    target_id: &'a str,
}

impl Claim {
    pub fn entity(item: Value) -> WriteResult<Self> {
        Self::new(item, "entity")
    }

    pub fn relation(item: Value) -> WriteResult<Self> {
        Self::new(item, "relation")
    }

    fn new(item: Value, kind: &str) -> WriteResult<Self> {
        let data = payload(&item, kind)?;
        let request = match (item.get("properties"), kind) {
            (Some(_), _) => RequestShape::Complete,
            (None, "entity") => RequestShape::BareEntity,
            (None, _) => RequestShape::BareRelation,
        };
        let id = item["id"].as_str().unwrap();
        // Local IDs are generated ASCII, including for sections with an excerpt before the ID.
        let start = data
            .get()
            .find(id)
            .ok_or_else(|| invalid("invalid local evidence ID"))?;
        Ok(Self {
            id: start..start + id.len(),
            data,
            request,
            sort_key: Self::sort_key(id),
        })
    }

    pub(super) fn generated(id: &str, item: &impl serde::Serialize) -> WriteResult<Self> {
        let data = serde_json::value::to_raw_value(item).map_err(|e| invalid(e.to_string()))?;
        // Generated code records always begin with the unescaped ASCII ID.
        let start = r#"{"id":""#.len();
        let range = start..start + id.len();
        if data.get().get(range.clone()) != Some(id) {
            return Err(invalid("invalid generated evidence ID"));
        }
        Ok(Self {
            data,
            id: range,
            request: RequestShape::Complete,
            sort_key: Self::sort_key(id),
        })
    }

    pub(super) fn id(&self) -> &str {
        &self.data.get()[self.id.clone()]
    }

    pub(super) fn reference(id: &str, kind: &str, name: &str) -> WriteResult<Self> {
        #[derive(serde::Serialize)]
        struct Reference<'a> {
            id: &'a str,
            name: &'a str,
            properties: Empty,
            #[serde(rename = "type")]
            kind: &'a str,
        }
        #[derive(serde::Serialize)]
        struct Empty {}
        if name.trim().is_empty() {
            return Err(invalid("name must be a nonempty string"));
        }
        let mut claim = Self::generated(
            id,
            &Reference {
                id,
                name,
                kind,
                properties: Empty {},
            },
        )?;
        claim.request = RequestShape::BareEntity;
        Ok(claim)
    }

    fn sort_key(id: &str) -> u64 {
        // Collapse common prefixes to one ordered byte, then compare seven hash
        // bytes inline. Unknown IDs sort after the preceding bucket; ties use the full ID.
        const PREFIXES: &[&str] = &[
            "code:call_target:",
            "code:calls:",
            "code:class:",
            "code:defines:",
            "code:dependency:",
            "code:depends_on:",
            "code:function:",
            "code:imports:",
            "code:imports_symbol:",
            "code:module:",
        ];
        let bucket = PREFIXES.partition_point(|&prefix| prefix <= id);
        let mut key = [u8::MAX; 8];
        if bucket != 0 {
            if let Some(tail) = id.strip_prefix(PREFIXES[bucket - 1]) {
                key.fill(0);
                let len = tail.len().min(7);
                key[1..1 + len].copy_from_slice(&tail.as_bytes()[..len]);
            }
        }
        key[0] = bucket as u8;
        u64::from_be_bytes(key)
    }

    fn sort(claims: &mut [Self]) {
        claims
            .sort_unstable_by(|a, b| a.sort_key.cmp(&b.sort_key).then_with(|| a.id().cmp(b.id())));
    }

    // Both local relation encoders end with these two generated ASCII IDs.
    // Read from the end so even nested properties cannot supply an endpoint.
    fn endpoints(&self) -> WriteResult<[&str; 2]> {
        let missing = || invalid("invalid local relation endpoints");
        let (head, target) = self
            .data
            .get()
            .strip_suffix("\"}")
            .and_then(|s| s.rsplit_once("\",\"target_id\":\""))
            .ok_or_else(missing)?;
        let (_, source) = head.rsplit_once(",\"source_id\":\"").ok_or_else(missing)?;
        Ok([source, target])
    }
}

#[test]
fn local_requests_keep_omitted_properties_and_use_only_top_level_endpoints() {
    let name = "한글 \"quoted\"\\path\n";
    let reference = Claim::reference("code:dependency:a", "dependency", name).unwrap();
    let document = Claim::entity(json!({"id":"doc","name":name,"type":"document"})).unwrap();
    let edge = json!({"id":"edge","relation_type":"contains","source_id":"doc","target_id":"part"});
    let bare = Claim::relation(edge.clone()).unwrap();
    for (claim, expected) in [
        (
            reference,
            json!({"id":"code:dependency:a","name":name,"type":"dependency"}),
        ),
        (document, json!({"id":"doc","name":name,"type":"document"})),
        (bare, edge.clone()),
    ] {
        assert_eq!(serde_json::to_string(&claim).unwrap(), expected.to_string());
        assert_eq!(parse(claim.data.get()).unwrap()["properties"], json!({}));
    }
    let mut nested = edge;
    nested["properties"] = json!({"source_id":"false","target_id":"false","name":name});
    let relation = Claim::relation(nested.clone()).unwrap();
    assert_eq!(relation.endpoints().unwrap(), ["doc", "part"]);
    assert_eq!(
        serde_json::to_string(&relation).unwrap(),
        nested.to_string()
    );
}

#[test]
fn clustered_claims_preserve_lexical_order_across_prefixes_and_collisions() {
    let mut ids = [
        "code:imports_symbol:fff",
        "code:imports:fff",
        "code:depends_on:123",
        "code:dependency:fff",
        "code:calls:abc1234f:1",
        "code:calls:abc1234a:2",
        "code:calls:abc1234a:10",
        "code:call_target:1",
        "code:call_target_new:1",
        "code:class:",
        "code:class:0",
        "code:module:1",
        "code:unknown:2",
        "doc:2",
        "a",
    ];
    let mut claims: Vec<_> = ids
        .iter()
        .map(|id| {
            Claim::entity(json!({"id":id,"type":"section","name":"test","excerpt":"한글"})).unwrap()
        })
        .collect();
    ids.sort_unstable();
    Claim::sort(&mut claims);
    assert!(claims.iter().map(Claim::id).eq(ids));
}

impl serde::Serialize for Claim {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Deserialize, serde::Serialize)]
        struct BareEntity<'a> {
            id: &'a str,
            #[serde(borrow)]
            name: &'a RawValue,
            #[serde(rename = "type")]
            kind: &'a str,
        }
        match self.request {
            RequestShape::Complete => self.data.serialize(serializer),
            RequestShape::BareEntity => serde_json::from_str::<BareEntity>(self.data.get())
                .map_err(serde::ser::Error::custom)?
                .serialize(serializer),
            RequestShape::BareRelation => serde_json::from_str::<BareRelation>(self.data.get())
                .map_err(serde::ser::Error::custom)?
                .serialize(serializer),
        }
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

enum Payloads<'a> {
    Local([Vec<Claim>; 2]),
    External(Vec<(&'static str, &'a str, Box<RawValue>)>),
}

impl serde::Serialize for Payloads<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Local(groups) => {
                serializer.collect_seq(["entity", "relation"].into_iter().zip(groups).flat_map(
                    |(kind, claims)| {
                        claims
                            .iter()
                            .map(move |claim| (kind, claim.id(), &claim.data))
                    },
                ))
            }
            Self::External(items) => items.serialize(serializer),
        }
    }
}

// Keep the sorted keys and ordered triples of the original applied digest. The JSON
// stored in SQLite is also the raw third element, not a second in-memory object tree.
#[derive(serde::Serialize)]
struct Applied<'a> {
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<&'a Value>,
    note_text: Option<&'a str>,
    payloads: Payloads<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retired: Option<&'a Value>,
}

pub(super) fn replace(db: &Db<'_>, req: &Value, mode: Replacement) -> WriteResult<Value> {
    let local = matches!(mode, Replacement::Local(_));
    let approved_note = matches!(mode, Replacement::ApprovedNote);
    let delta = local && req.get("retired").is_some();
    // A project delta observes and applies under the same write lock. Fence
    // the previous revision here and publish only the final source and version.
    let observed = delta.then(now);
    let row = if delta {
        validate_checkpoint(req)?;
        let channel = text(req, "source_channel")?;
        let scope = origin(db, req, channel)?;
        db.one(
            "SELECT source_id,kind,scope_id,applied_revision,applied_digest,extractor_version,ontology_version
             FROM lifecycle_sources WHERE source_id=? AND revision=? AND applied_revision=revision
             AND state='applied' AND kind='local-code-project' AND scope_id IS ? AND source_channel=?",
            (text(req, "source_id")?, revision(req)? - 1, scope, channel),
        )?
        .ok_or_else(|| invalid("project delta requires its applied base revision"))?
    } else {
        if local && observe(db, req)?["status"] != "observed" {
            return Err(invalid("concurrent document observation"));
        }
        fence(db, req)?
    };
    if !delta && req["complete"] != true {
        return Err(invalid(
            "only complete, validated extraction may replace evidence",
        ));
    }
    let sid = text(&row, "source_id")?;
    let rev = revision(req)?;
    let scope = row["scope_id"].as_str();
    let applied = row["applied_revision"] == rev;
    // Keys retired below have no active row left; re-asserting them needs no probe.
    let mut inactive = HashSet::new();
    if delta {
        projection::track_retirements(db)?;
        let retired = req["retired"]
            .as_array()
            .ok_or_else(|| invalid("missing project retirements"))?;
        // Unary + excludes the source-only index from both target probes. A project can
        // have millions of active rows for a single source; both operands are text.
        // Keep the 16-byte probe usable on databases awaiting explicit migration.
        // One row per statement: a multi-row IN() spills an ephemeral table and a
        // statement journal to temp files, writing more than it saves.
        if !retired.is_empty() {
            let mut deactivate = db.conn.prepare_cached(
                "UPDATE lifecycle_evidence SET active=0 WHERE active=1 AND kind=?1 AND target_id=?2 AND +source_id=?3
                 AND substr(CAST(target_id AS BLOB),-8)=substr(CAST(?2 AS BLOB),-8)
                 AND substr(CAST(target_id AS BLOB),-16)=substr(CAST(?2 AS BLOB),-16)",
            )?;
            for key in retired {
                let (kind, id) = (key[0].as_str(), key[1].as_str());
                if deactivate.execute((kind, id, sid))? != 1 {
                    return Err(invalid("project evidence differs from its checkpoint"));
                }
                if let (Some(kind), Some(id)) = (kind, id) {
                    inactive.insert((kind, id));
                }
            }
        }
    }
    let retained = |kind: &str, id: &str| -> WriteResult<bool> {
        Ok(delta && !inactive.contains(&(kind, id)) && db.conn.prepare_cached(
            "SELECT 1 FROM lifecycle_evidence WHERE active=1 AND kind=?1 AND target_id=?2 AND +source_id=?3
             AND substr(CAST(target_id AS BLOB),-8)=substr(CAST(?2 AS BLOB),-8)
             AND substr(CAST(target_id AS BLOB),-16)=substr(CAST(?2 AS BLOB),-16)",
        )?.exists((kind,id,sid))?)
    };
    let counts = match &mode {
        Replacement::Local(groups) => [groups[0].len(), groups[1].len()],
        _ => ["entities", "relations"].map(|key| req[key].as_array().map_or(0, Vec::len)),
    };
    let [entities, relations] = counts;
    let mut bootstrap;
    let mut fresh = false;
    // Even small first imports can stream the graph instead of materializing a full merge.
    let initial = if local && rev == 1 && !delta && entities != 0 {
        // Hold the publication rows and the catalog leaves spanning the lifecycle
        // tables, guards and schema tail. A spilled page rewritten by later DDL
        // makes SQLite re-checksum every WAL frame after it. Seek by rowid so
        // the cursors stay on the catalog, not an automatic covering index.
        bootstrap = db.conn.prepare_cached(
            "SELECT g.writing,s.applied_revision,v.revision,m.rowid,l.rowid,t.rowid
             FROM lifecycle_state g CROSS JOIN lifecycle_sources s
             CROSS JOIN lifecycle_versions v ON v.source_id=s.source_id AND v.revision=s.revision
             CROSS JOIN sqlite_master m CROSS JOIN sqlite_master l CROSS JOIN sqlite_master t
             WHERE g.id=1 AND s.source_id=? AND m.rowid=(SELECT max(rowid) FROM sqlite_master)
             AND l.rowid=(SELECT rowid FROM sqlite_master WHERE name='lifecycle_state')
             AND t.rowid=(SELECT rowid FROM sqlite_master WHERE name='lifecycle_guard_entities_insert')
             AND NOT EXISTS (SELECT 1 FROM lifecycle_managed)
             AND NOT EXISTS (SELECT 1 FROM entities) AND NOT EXISTS (SELECT 1 FROM relations)",
        )?;
        let mut pages = bootstrap.query((sid,))?;
        fresh = pages.next()?.is_some();
        Some(projection::Initial {
            source: sid,
            location: text(&row, "location")?,
            entities,
            relations,
            pages,
        })
    } else {
        None
    };
    let mut entity_ids = HashSet::new();
    let mut external = Vec::with_capacity(if local { 0 } else { entities + relations });
    for (index, (kind, key)) in [("entity", "entities"), ("relation", "relations")]
        .into_iter()
        .enumerate()
    {
        let mut seen = HashSet::with_capacity(counts[index]);
        let mut add = |id, endpoints: Option<[&str; 2]>| {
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
            if !fresh {
                db.enroll(kind, id, scope)?;
            }
            Ok(())
        };
        match &mode {
            Replacement::Local(groups) => {
                for claim in &groups[index] {
                    let endpoints = (kind == "relation")
                        .then(|| claim.endpoints())
                        .transpose()?;
                    add(claim.id(), endpoints)?;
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
                    let id = text(item, "id")?;
                    add(id, endpoints)?;
                    external.push((kind, id, raw));
                }
            }
        }
        if kind == "entity" {
            entity_ids = seen;
        }
    }
    drop(entity_ids);
    let payloads = match mode {
        Replacement::Local(groups) => Payloads::Local(groups),
        _ => Payloads::External(external),
    };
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
    if user_note && !row["applied_revision"].is_null() && !approved_note {
        return Err(invalid(
            "user-note revision requires a bound revise-note approval",
        ));
    }
    if !delta {
        deactivate_source(db, sid)?;
    }
    if entities + relations != 0 {
        let mut stmt = db
            .conn
            .prepare_cached("INSERT INTO lifecycle_evidence VALUES (?,?,?,?,?,1)")?;
        // Reset keeps SQLite bindings. A local group changes only the target and payload.
        stmt.raw_bind_parameter(1, sid)?;
        stmt.raw_bind_parameter(2, rev)?;
        let insert =
            |stmt: &mut rusqlite::Statement<'_>, id: &str, data: &RawValue| -> WriteResult<()> {
                stmt.raw_bind_parameter(4, id)?;
                stmt.raw_bind_parameter(5, data.get())?;
                if stmt.raw_execute()? != 1 {
                    return Err(invalid("incomplete lifecycle batch"));
                }
                Ok(())
            };
        match input.payloads {
            Payloads::Local(mut groups) => {
                // Only bulk loads need to cluster both B-trees after hashing.
                if initial.is_some() && entities + relations >= 1024 {
                    for claims in &mut groups {
                        Claim::sort(claims);
                    }
                }
                let kinds = ["entity", "relation"];
                if fresh {
                    let mut owners = db
                        .conn
                        .prepare_cached("INSERT INTO lifecycle_managed VALUES (?,?,?)")?;
                    owners.raw_bind_parameter(3, scope)?;
                    for (kind, claims) in kinds.into_iter().zip(&groups) {
                        owners.raw_bind_parameter(1, kind)?;
                        for claim in claims {
                            owners.raw_bind_parameter(2, claim.id())?;
                            if owners.raw_execute()? != 1 {
                                return Err(invalid("incomplete lifecycle batch"));
                            }
                        }
                    }
                }
                for (kind, claims) in kinds.into_iter().zip(groups) {
                    stmt.raw_bind_parameter(3, kind)?;
                    for claim in claims {
                        insert(&mut stmt, claim.id(), &claim.data)?;
                    }
                }
            }
            Payloads::External(items) => {
                for (kind, id, data) in items {
                    stmt.raw_bind_parameter(3, kind)?;
                    insert(&mut stmt, id, &data)?;
                }
            }
        }
    }
    if let Some(observed) = observed {
        finish_delta(db, req, &row, &hash, &observed)?;
    } else {
        finish(db, sid, rev, &hash, &req["checkpoint"], "applied", note)?;
    }
    let review = projection::project(db, initial)?;
    Ok(json!({
        "status": if review { "review" } else { "applied" }, "source_id":sid,
        "entities":entities, "relations":relations
    }))
}

fn finish_delta(
    db: &Db<'_>,
    req: &Value,
    base: &Value,
    digest: &str,
    observed: &str,
) -> WriteResult<()> {
    let sid = text(req, "source_id")?;
    let (rev, version, hash, extractor, ontology) = token(req)?;
    let applied = now();
    db.write_one(
        "UPDATE lifecycle_sources SET revision=?1,applied_revision=?1,source_version=?2,
         content_hash=?3,extractor_version=?4,ontology_version=?5,location=?6,
         applied_digest=?7,checkpoint=?8,state='applied',note_text=NULL,updated_at=?9
         WHERE source_id=?10",
        (
            rev,
            version,
            hash,
            extractor,
            ontology,
            text(req, "location")?,
            digest,
            encode(&req["checkpoint"])?,
            &applied,
            sid,
        ),
    )?;
    db.write_one(
        "INSERT INTO lifecycle_versions (source_id,revision,token,state,observed_at,applied_at)
         VALUES (?,?,?,'applied',?,?)",
        (sid, rev, version_token(req, Some(base))?, observed, applied),
    )?;
    // Preserve both logical generations for approvals, history and replay.
    db.write_one(
        "UPDATE lifecycle_state SET generation=generation+2,wiki_dirty=1 WHERE id=1",
        (),
    )
}

fn deactivate_source(db: &Db<'_>, sid: &str) -> WriteResult<()> {
    db.exec(
        "UPDATE lifecycle_evidence SET active=0 WHERE source_id=?1 AND active=1
         AND substr(source_id,-12)=substr(?1,-12)",
        (sid,),
    )?;
    Ok(())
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
    deactivate_source(db, sid)?;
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
