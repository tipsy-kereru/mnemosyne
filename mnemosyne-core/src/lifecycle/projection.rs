use super::*;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

type Key<'a> = (&'a str, &'a str);

// Legacy graph columns can contain empty strings, unlike new request fields.
fn column<'a>(row: &'a Value, name: &str) -> WriteResult<&'a str> {
    row[name]
        .as_str()
        .ok_or_else(|| invalid(format!("invalid lifecycle column: {name}")))
}

struct Origin {
    source: String,
    location: String,
    scope: Value,
    channel: Value,
}

impl Origin {
    fn channel(&self) -> WriteResult<&str> {
        self.channel
            .as_str()
            .ok_or_else(|| invalid("invalid lifecycle column: source_channel"))
    }
}

struct Evidence {
    kind: String,
    target: String,
    revision: i64,
    origin: Rc<Origin>,
}

fn evidence_rows(db: &Db<'_>, sql: &str) -> WriteResult<Vec<(Evidence, String)>> {
    let mut stmt = db.conn.prepare_cached(sql)?;
    let mut rows = stmt.query(())?;
    let mut result: Vec<(Evidence, String)> = Vec::new();
    while let Some(row) = rows.next()? {
        let source = row
            .get_ref(2)?
            .as_str()
            .map_err(|_| invalid("invalid evidence source"))?;
        let revision = row.get(3)?;
        // A project repeats the same source, location and scope on every claim.
        // Legacy claims instead carry their own provenance inside the payload.
        let origin = match result.last() {
            Some((prev, _))
                if revision != 0 && prev.revision != 0 && prev.origin.source == source =>
            {
                Rc::clone(&prev.origin)
            }
            _ => Rc::new(Origin {
                source: source.to_owned(),
                location: row.get(5)?,
                scope: row.get::<_, Option<String>>(6)?.into(),
                channel: row.get::<_, Option<String>>(7)?.into(),
            }),
        };
        let meta = Evidence {
            kind: row.get(0)?,
            target: row.get(1)?,
            revision,
            origin,
        };
        result.push((meta, row.get(4)?));
    }
    Ok(result)
}

struct Projected<'a> {
    origin: &'a Origin,
    properties: Box<str>,
    identity: Identity,
}

enum Identity {
    Entity {
        kind: String,
        name: String,
    },
    Relation {
        source: String,
        target: String,
        kind: String,
    },
}

#[derive(Default)]
struct Reviews<'a> {
    sources: BTreeSet<(&'a str, &'a str, &'a str)>,
    details: Vec<(&'a str, &'a str, i64, String)>,
}

fn provenance(item: &Value, source: &str, revision: i64, location: &str) -> Value {
    let mut record = json!({"source_id":source,"revision":revision,"location":location});
    for field in ["locator", "excerpt"] {
        if let Some(value) = item.get(field) {
            record[field] = value.clone();
        }
    }
    record
}

fn annotate(properties: &mut Value, evidence: Vec<Value>, locations: BTreeSet<&str>, review: bool) {
    properties["evidence"] = Value::Array(evidence);
    properties["source_files"] = json!(locations);
    properties["source_file"] = json!(locations
        .iter()
        .next()
        .copied()
        .unwrap_or("graph://legacy-unattributed"));
    properties["review_required"] = Value::Bool(review);
}

// A single local claim needs only its properties and optional provenance.
// Borrow the original JSON values so the SQL projection never builds an object tree.
#[derive(serde::Deserialize)]
struct LocalClaim<'a> {
    #[serde(borrow)]
    properties: BTreeMap<&'a str, LocalProperty<'a>>,
    #[serde(borrow)]
    excerpt: Option<&'a RawValue>,
    #[serde(borrow)]
    locator: Option<&'a RawValue>,
}

#[derive(serde::Serialize)]
struct LocalEvidence<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    excerpt: Option<&'a RawValue>,
    location: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    locator: Option<&'a RawValue>,
    revision: i64,
    source_id: &'a str,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum LocalProperty<'a> {
    Raw(&'a RawValue),
    Evidence([&'a LocalEvidence<'a>; 1]),
    File(&'a str),
    Files([&'a str; 1]),
    Review(bool),
}

impl<'de: 'a, 'a> serde::Deserialize<'de> for LocalProperty<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        serde::Deserialize::deserialize(d).map(Self::Raw)
    }
}

// One validated local claim has no competing properties or corrections. Render
// it inside INSERT ... SELECT so SQLite can consume each result immediately.
pub(super) fn register(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DIRECTONLY
        | FunctionFlags::SQLITE_DETERMINISTIC;
    let json_error = |e| rusqlite::Error::UserFunctionError(Box::new(e));
    // Local edges have no per-row excerpt or locator. SQLite already decoded
    // the payload for the endpoints; only merge its properties into the template.
    conn.create_scalar_function("mnemosyne_project_relation", 2, flags, move |ctx| {
        let props = ctx
            .get_raw(0)
            .as_str()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if props == "{}" {
            return ctx.get::<String>(1);
        }
        let defaults = ctx.get_or_create_aux(
            1,
            |value| -> Result<_, Box<dyn std::error::Error + Send + Sync>> {
                Ok(serde_json::from_slice::<BTreeMap<String, Box<RawValue>>>(
                    value.as_bytes()?,
                )?)
            },
        )?;
        let mut fields: BTreeMap<&str, &RawValue> =
            serde_json::from_str(props).map_err(json_error)?;
        fields.extend(defaults.iter().map(|(k, v)| (k.as_str(), v.as_ref())));
        serde_json::to_string(&fields).map_err(json_error)
    })?;
    conn.create_scalar_function("mnemosyne_project_properties", 4, flags, move |ctx| {
        let field = |i| {
            ctx.get_raw(i)
                .as_str()
                .map_err(|_| rusqlite::Error::InvalidQuery)
        };
        let LocalClaim {
            mut properties,
            excerpt,
            locator,
        } = serde_json::from_str(field(0)?).map_err(json_error)?;
        let location = field(3)?;
        let record = LocalEvidence {
            excerpt,
            location,
            locator,
            revision: ctx.get(2)?,
            source_id: field(1)?,
        };
        properties.insert("evidence", LocalProperty::Evidence([&record]));
        properties.insert("review_required", LocalProperty::Review(false));
        properties.insert("source_file", LocalProperty::File(location));
        properties.insert("source_files", LocalProperty::Files([location]));
        serde_json::to_string(&properties).map_err(json_error)
    })
}

fn merge<'a>(
    (kind, id): Key<'a>,
    items: &mut [(&'a Evidence, Value)],
    corrections: &[&'a Value],
    reviews: &mut Reviews<'a>,
) -> WriteResult<Projected<'a>> {
    let (first, ref payload) = items[0];
    let fields: &[&str] = if kind == "entity" {
        &["type", "name"]
    } else {
        &["source_id", "target_id", "relation_type"]
    };

    let mut properties = json!({});
    let mut conflicts: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let mut evidence = Vec::with_capacity(items.len());
    let mut locations = BTreeSet::new();
    for &(meta, ref item) in items.iter() {
        for &field in fields {
            if item[field] != payload[field] {
                return Err(invalid(format!(
                    "incompatible identity for {kind} {id}: {field}"
                )));
            }
        }
        let location = meta.origin.location.as_str();
        if !location.is_empty() {
            locations.insert(location);
        }
        evidence.push(provenance(
            item,
            &meta.origin.source,
            meta.revision,
            location,
        ));
        for (prop, value) in item["properties"]
            .as_object()
            .ok_or_else(|| invalid("invalid evidence properties"))?
        {
            if RESERVED.contains(&prop.as_str()) {
                continue;
            }
            if let Some(existing) = properties.get(prop) {
                if !same(existing, value) {
                    conflicts.entry(prop).or_default().push(json!({
                        "existing": existing,
                        "incoming": value,
                        "source_id": meta.origin.source,
                        "revision": meta.revision,
                        "resolution": "unresolved",
                    }));
                }
            } else {
                properties[prop] = value.clone();
            }
        }
    }
    let mut review = !conflicts.is_empty();
    if review {
        properties["conflicts"] = json!(conflicts);
        for &(meta, _) in items.iter() {
            if meta.revision != 0 {
                reviews.sources.insert((kind, id, &meta.origin.source));
            }
        }
    }

    let mut refs = Vec::with_capacity(corrections.len());
    for &correction in corrections {
        let record_id = column(correction, "record_id")?;
        let change = parse(column(correction, "change_json")?)?;
        let prop = text(&change, "property")?;
        for &(meta, ref item) in items.iter() {
            let Some(value) = item["properties"].get(prop) else {
                continue;
            };
            if same(value, &change["value"]) {
                continue;
            }
            review = true;
            let source = meta.origin.source.as_str();
            let rev = meta.revision;
            let detail = encode(&json!({
                "property": prop,
                "source_value": value,
                "corrected_value": change["value"],
            }))?;
            reviews.details.push((record_id, source, rev, detail));
            reviews.sources.insert((kind, id, source));
        }
        properties[prop] = change["value"].clone();
        refs.push(json!({
            "record_id": record_id,
            "property": prop,
            "effective_scope": change["effective_scope"],
        }));
    }
    if !refs.is_empty() {
        properties["corrections"] = Value::Array(refs);
    }
    annotate(&mut properties, evidence, locations, review);
    let origin = first.origin.as_ref();
    let mut take = |name: &str| match items[0].1.get_mut(name).map(Value::take) {
        Some(Value::String(s)) => Ok(s),
        _ => Err(invalid(format!("invalid lifecycle column: {name}"))),
    };
    let identity = if kind == "entity" {
        Identity::Entity {
            kind: take("type")?,
            name: take("name")?,
        }
    } else {
        Identity::Relation {
            source: take("source_id")?,
            target: take("target_id")?,
            kind: take("relation_type")?,
        }
    };
    Ok(Projected {
        origin,
        properties: encode(&properties)?.into_boxed_str(),
        identity,
    })
}

fn endpoints_visible(
    db: &Db<'_>,
    endpoints: [&str; 2],
    visible: &HashSet<&str>,
    full: bool,
) -> WriteResult<bool> {
    for id in endpoints {
        // An affected managed node may still have its old row until publish.
        if visible.contains(id) {
            continue;
        }
        let outside = if full {
            "SELECT 1 FROM entities WHERE id=?1 AND NOT EXISTS (
               SELECT 1 FROM lifecycle_managed WHERE kind='entity' AND target_id=?1)"
        } else {
            "SELECT 1 FROM entities WHERE id=?1 AND NOT EXISTS (
               SELECT 1 FROM lifecycle_projection_dirty d JOIN lifecycle_managed m USING(kind,target_id)
               WHERE d.kind='entity' AND d.target_id=?1)"
        };
        if db.one(outside, (id,))?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn block(db: &Db<'_>, id: &str, [source, target]: [&str; 2]) -> WriteResult<()> {
    db.exec(
        "INSERT OR IGNORE INTO lifecycle_projection_blocked VALUES (?1,?2),(?1,?3)",
        (id, source, target),
    )?;
    Ok(())
}

// Favor incremental work below the noisy crossover in scripts/bench/projection.py.
const FULL_PERCENT: i64 = 90;

// Install once, in the first delta's transaction. Older full-replacement writers
// can then retire a project containing rows from more than one applied revision.
pub(super) fn track_retirements(db: &Db<'_>) -> WriteResult<()> {
    if db
        .conn
        .prepare_cached(
            "SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='lifecycle_project_revision'
         AND instr(sql,'OLD.applied_revision')>0",
        )?
        .exists(())?
    {
        db.batch("DROP TRIGGER main.lifecycle_project_revision")?;
        install_retirements(db)?;
    }
    Ok(())
}

pub(super) fn install_retirements(db: &Db<'_>) -> WriteResult<()> {
    db.batch(
        "CREATE TRIGGER lifecycle_project_retire AFTER UPDATE OF active ON lifecycle_evidence
         WHEN OLD.active=1 AND NEW.active=0
         BEGIN
            INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES (OLD.kind,OLD.target_id);
         END;
         CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision ON lifecycle_sources
         BEGIN
            INSERT OR IGNORE INTO lifecycle_projection_dirty
            SELECT kind,target_id FROM lifecycle_evidence
            WHERE source_id=NEW.source_id AND substr(source_id,-12)=substr(NEW.source_id,-12)
              AND revision=NEW.applied_revision;
         END;",
    )
}

// Keep the full source for outgoing and FK probes. The target bucket only
// narrows the search; pair readers always check the full target too.
const PAIR: &str = "CREATE INDEX lifecycle_project_pair ON relations(source_id,substr(CAST(target_id AS BLOB),-6))";
const PREVIOUS_PAIR: &str = "CREATE INDEX lifecycle_project_pair ON relations(source_id,substr(CAST(target_id AS BLOB),-12))";
const WIDE_PAIR: &str = "CREATE INDEX lifecycle_project_pair ON relations(source_id,target_id)";

fn needs_install(db: &Db<'_>) -> WriteResult<bool> {
    let installed: i64 = db.conn.prepare_cached(
        "SELECT count(*) FROM sqlite_master WHERE name IN (
            'lifecycle_projection_dirty','lifecycle_projection_blocked','lifecycle_projection_review',
            'lifecycle_project_revision','lifecycle_project_move','lifecycle_project_change',
            'lifecycle_project_legacy','lifecycle_project_node_add','lifecycle_project_node_remove',
            'lifecycle_project_node_move','lifecycle_project_edge_add','lifecycle_project_edge_move')
            AND (name!='lifecycle_project_revision' OR instr(sql,'OLD.applied_revision')>0
                 OR EXISTS (SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='lifecycle_project_retire'))"
    )?.query_row((), |row| row.get(0))?;
    match installed {
        0 => Ok(true),
        12 => Ok(false),
        _ => Err(invalid("incomplete projection schema")),
    }
}

fn install_projection(db: &Db<'_>) -> WriteResult<()> {
    db.batch(include_str!("projection.sql"))?;
    db.batch(PAIR)?;
    compact_indexes(db, false)
}

pub(super) const OLD_TARGETS: [&str; 4] = [
    "CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(active,kind,target_id)",
    "CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(kind,target_id) WHERE active=1",
    "CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(kind,substr(CAST(target_id AS BLOB),-16)) WHERE active=1",
    "CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(substr(CAST(target_id AS BLOB),-16)) WHERE active=1",
];
pub(super) const OLD_SOURCE: &str =
    "CREATE INDEX lifecycle_active_source ON lifecycle_evidence(source_id) WHERE active=1";

// Rebuilding an existing full index scans all history. Reserve that for explicit migration.
pub(super) fn compact_indexes(db: &Db<'_>, migrate: bool) -> WriteResult<()> {
    let (source_index, pair): (bool, Option<String>) = db
        .conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='idx_relations_source'
            AND sql='CREATE INDEX idx_relations_source ON relations(source_id)'),
         (SELECT sql FROM sqlite_master WHERE type='index' AND name='lifecycle_project_pair')",
        )?
        .query_row((), |row| Ok((row.get(0)?, row.get(1)?)))?;
    if migrate && matches!(pair.as_deref(), Some(PREVIOUS_PAIR | WIDE_PAIR)) {
        db.batch("DROP INDEX main.lifecycle_project_pair")?;
        db.batch(PAIR)?;
    }
    if migrate {
        let (wide_target, wide_source) = db.conn.query_row(
            "SELECT (SELECT sql FROM sqlite_master WHERE type='index' AND name='lifecycle_evidence_active'),
                    (SELECT sql FROM sqlite_master WHERE type='index' AND name='lifecycle_active_source')",
            (),
            |row| {
                use rusqlite::types::ValueRef::Text;
                let target = row.get_ref(0)?;
                Ok((
                    OLD_TARGETS.iter().any(|sql| target == Text(sql.as_bytes())),
                    row.get_ref(1)? == Text(OLD_SOURCE.as_bytes()),
                ))
            },
        )?;
        if wide_target {
            db.batch(
                "DROP INDEX main.lifecycle_evidence_active;
                 CREATE INDEX main.lifecycle_evidence_active ON lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1;",
            )?;
        }
        if wide_source {
            db.batch(
                "DROP INDEX main.lifecycle_active_source;
                 CREATE INDEX main.lifecycle_active_source ON lifecycle_evidence(substr(source_id,-12)) WHERE active=1;",
            )?;
        }
    }
    if source_index && matches!(pair.as_deref(), Some(PAIR | PREVIOUS_PAIR | WIDE_PAIR)) {
        db.batch("DROP INDEX main.idx_relations_source")?;
    }
    Ok(())
}

fn prepare_projection(db: &Db<'_>) -> WriteResult<bool> {
    // Drive each lookup from the small work set, not from all active evidence.
    db.exec(
        "INSERT OR IGNORE INTO lifecycle_projection_dirty
         SELECT e.kind,e.target_id FROM lifecycle_projection_dirty d
         CROSS JOIN lifecycle_evidence e ON e.source_id=d.target_id
             AND substr(e.source_id,-12)=substr(d.target_id,-12)
         WHERE d.kind='source' AND e.active=1",
        (),
    )?;
    // Bound both probes by the direct work set. A tiny change must not count
    // the whole graph, including when most rows are hidden or unmanaged.
    let full = db.one(
        "WITH budget(n) AS (
             SELECT count(*) * 100 / ? FROM lifecycle_projection_dirty WHERE kind IN ('entity','relation'))
         SELECT 1 FROM budget WHERE n>0
         AND NOT EXISTS (SELECT 1 FROM lifecycle_managed LIMIT 1 OFFSET (SELECT n FROM budget))
         AND NOT EXISTS (SELECT 1 FROM (SELECT id FROM entities UNION ALL SELECT id FROM relations)
                         LIMIT 1 OFFSET (SELECT n FROM budget))",
        (FULL_PERCENT,),
    )?.is_some();
    if full {
        db.exec("DELETE FROM lifecycle_projection_blocked", ())?;
        db.exec("DELETE FROM lifecycle_projection_review", ())?;
        db.exec(
            "UPDATE lifecycle_sources SET state='applied' WHERE state='review'",
            (),
        )?;
        return Ok(true);
    }
    // A visible node with surviving, unhidden support cannot change edge visibility.
    // Directly dirty edges stay queued, even when both endpoints pass this test.
    db.exec(
        "WITH endpoints AS (
            SELECT d.target_id FROM lifecycle_projection_dirty d WHERE d.kind='entity' AND (
                NOT EXISTS (SELECT 1 FROM entities WHERE id=d.target_id)
                OR EXISTS (SELECT 1 FROM lifecycle_changes c
                    WHERE c.target_kind='entity' AND c.target_id=d.target_id AND c.active=1
                    AND c.action IN ('archive','exclude'))
                OR NOT EXISTS (
                    SELECT 1 FROM lifecycle_evidence e JOIN lifecycle_sources s USING(source_id)
                    WHERE e.kind='entity' AND e.target_id=d.target_id AND e.active=1
                    AND substr(CAST(e.target_id AS BLOB),-8)=substr(CAST(d.target_id AS BLOB),-8)
                    AND substr(CAST(e.target_id AS BLOB),-16)=substr(CAST(d.target_id AS BLOB),-16)
                    AND NOT EXISTS (SELECT 1 FROM lifecycle_changes c
                        WHERE c.target_kind='source' AND c.target_id=e.source_id AND c.active=1
                        AND c.action IN ('archive','exclude')))))
         INSERT OR IGNORE INTO lifecycle_projection_dirty
         SELECT 'relation',r.id FROM endpoints d CROSS JOIN relations r ON r.source_id=d.target_id
         UNION ALL SELECT 'relation',r.id FROM endpoints d CROSS JOIN relations r ON r.target_id=d.target_id
         UNION ALL SELECT 'relation',b.relation_id FROM endpoints d
         CROSS JOIN lifecycle_projection_blocked b ON b.endpoint=d.target_id",
        (),
    )?;
    db.exec(
        "DELETE FROM lifecycle_projection_blocked WHERE relation_id IN (
            SELECT target_id FROM lifecycle_projection_dirty WHERE kind='relation')",
        (),
    )?;
    // Only clear a source if every outstanding conflict is being recomputed.
    db.exec(
        "UPDATE lifecycle_sources SET state='applied' WHERE state='review' AND source_id IN (
            SELECT p.source_id FROM lifecycle_projection_dirty d
            CROSS JOIN lifecycle_projection_review p USING(kind,target_id))
         AND NOT EXISTS (
            SELECT 1 FROM lifecycle_projection_review p WHERE p.source_id=lifecycle_sources.source_id
            AND NOT EXISTS (SELECT 1 FROM lifecycle_projection_dirty d
                            WHERE d.kind=p.kind AND d.target_id=p.target_id))",
        (),
    )?;
    db.exec(
        "DELETE FROM lifecycle_projection_review WHERE (kind,target_id) IN (
            SELECT kind,target_id FROM lifecycle_projection_dirty)",
        (),
    )?;
    Ok(false)
}

pub(super) struct Initial<'a> {
    pub source: &'a str,
    pub location: &'a str,
    pub entities: usize,
    pub relations: usize,
    pub pages: rusqlite::Rows<'a>,
}

impl Initial<'_> {
    fn publish(self, db: &Db<'_>, install: bool) -> WriteResult<()> {
        let timestamp = now();
        // Finishing the source advanced the generation. Keep the updated gate
        // resident across FTS and history, which do not probe it on every row.
        let mut gate = db
            .conn
            .prepare_cached("SELECT generation FROM lifecycle_state WHERE id=1")?;
        let mut cursor = gate.query(())?;
        let generation: i64 = cursor
            .next()?
            .ok_or_else(|| invalid("missing lifecycle state"))?
            .get(0)?;
        let at = timestamp.as_str();
        // The (source, revision, kind, target) key supplies the same history
        // and parallel-edge order as the general merge, without a sorter.
        // Keep the writing gate open as the outer cursor: all three insert
        // triggers probe that page per row, even as dirty pages spill.
        let insert_nodes = |limit: i64, after: &str| {
            db.exec(
            "INSERT INTO entities (id,type,name,properties,created_at,updated_at,version,scope_id,source_channel)
             SELECT e.target_id,json_extract(e.payload,'$.type'),json_extract(e.payload,'$.name'),
                    mnemosyne_project_properties(e.payload,e.source_id,e.revision,s.location),
                    ?2,?2,?3,s.scope_id,s.source_channel
             FROM lifecycle_state g CROSS JOIN lifecycle_sources s
             CROSS JOIN lifecycle_evidence e ON e.source_id=s.source_id
             WHERE g.id=1 AND g.writing=1 AND s.source_id=?1 AND substr(e.source_id,-12)=substr(?1,-12)
               AND e.revision=1 AND e.kind='entity' AND e.active=1 AND e.target_id>?5
             ORDER BY e.target_id LIMIT ?4", (self.source, at, generation, limit, after))
        };
        let nodes = if bulk_fts(db, self.entities)? {
            let mut count = insert_nodes((self.entities - FTS_TAIL) as i64, "")?;
            // Seek the tail by key instead of rescanning the bulk prefix.
            finish_bulk_fts(db, |i| {
                let after: String = db
                    .conn
                    .query_row("SELECT max(id) FROM entities", (), |r| r.get(0))?;
                count += insert_nodes(if i + 1 == FTS_TAIL { -1 } else { 1 }, &after)?;
                Ok(())
            })?;
            count
        } else {
            insert_nodes(-1, "")?
        };
        let history = db.exec(
            "INSERT INTO entity_history (entity_id,type,name,properties,changed_at,change_type,version)
             SELECT id,type,name,properties,updated_at,'projected',version FROM entities ORDER BY rowid", ())?;
        let mut defaults = json!({});
        annotate(
            &mut defaults,
            vec![provenance(&Value::Null, self.source, 1, self.location)],
            BTreeSet::from([self.location]),
            false,
        );
        let defaults = encode(&defaults)?;
        // Release all cursors before DDL. Build the empty pair index just
        // before populating it, so its root doesn't spill during node writes.
        drop(self.pages);
        drop(cursor);
        if install {
            install_projection(db)?;
        }
        // One statement maintains both endpoint indexes without repeated
        // statement journals or a tightly packed post-load index build.
        let edges = db.exec(
            "INSERT INTO relations (id,source_id,target_id,relation_type,properties,created_at,version,scope_id,source_channel)
             SELECT e.target_id,json_extract(e.payload,'$.source_id'),json_extract(e.payload,'$.target_id'),
                    json_extract(e.payload,'$.relation_type'),
                    mnemosyne_project_relation(json_extract(e.payload,'$.properties'),?4),
                    ?2,?3,s.scope_id,s.source_channel
             FROM lifecycle_state g CROSS JOIN lifecycle_sources s
             CROSS JOIN lifecycle_evidence e ON e.source_id=s.source_id
             WHERE g.id=1 AND g.writing=1 AND s.source_id=?1 AND substr(e.source_id,-12)=substr(?1,-12)
               AND e.revision=1 AND e.kind='relation' AND e.active=1
             ORDER BY e.target_id", (self.source, at, generation, defaults.as_str()))?;
        if nodes != self.entities || history != nodes || edges != self.relations {
            return Err(invalid("incomplete lifecycle batch"));
        }
        Ok(())
    }
}

fn has_fts(db: &Db<'_>) -> WriteResult<bool> {
    Ok(db
        .conn
        .prepare_cached(
            "SELECT 1 FROM main.sqlite_master WHERE type='table' AND name='entity_fts'
             AND sql LIKE 'CREATE VIRTUAL TABLE entity_fts USING fts5(%'",
        )?
        .exists(())?)
}

fn bulk_fts(db: &Db<'_>, count: usize) -> WriteResult<bool> {
    Ok(count >= 1024
        && has_fts(db)?
        && !db
            .conn
            .prepare_cached(
                "SELECT 1 FROM main.entities UNION ALL SELECT 1 FROM main.entity_fts_idx
             UNION ALL SELECT 1 FROM main.entity_fts_config
             WHERE k IN ('automerge','crisismerge','usermerge')",
            )?
            .exists(())?)
}

const FTS_TAIL: usize = 3;

fn finish_bulk_fts(
    db: &Db<'_>,
    mut insert: impl FnMut(usize) -> WriteResult<()>,
) -> WriteResult<()> {
    // On a pristine index, start two one-block merges with a new segment
    // between them. The single optimize then leaves the bulk run deep enough
    // for several levels of small incremental merges to avoid rewriting it.
    for i in 0..FTS_TAIL {
        insert(i)?;
        if i + 1 < FTS_TAIL {
            db.exec(
                "INSERT INTO main.entity_fts(entity_fts,rank) VALUES('merge',-1)",
                (),
            )?;
        }
    }
    db.exec(
        "INSERT INTO main.entity_fts(entity_fts) VALUES('optimize')",
        (),
    )?;
    Ok(())
}

pub(super) fn project(db: &Db<'_>, initial: Option<Initial<'_>>) -> WriteResult<bool> {
    let install = needs_install(db)?;
    // Check the schema and pending work even when the edit itself changed no claims.
    if !install
        && !db.emit_delta
        && !db
            .conn
            .prepare_cached("SELECT 1 FROM lifecycle_projection_dirty")?
            .exists(())?
    {
        return Ok(db
            .conn
            .prepare_cached("SELECT 1 FROM lifecycle_projection_review")?
            .exists(())?);
    }
    let full = install || prepare_projection(db)?;
    let changes = db.all(if full {
        "SELECT target_kind,target_id,action,record_id,change_json FROM lifecycle_changes
         WHERE active=1 AND action IN ('archive','exclude','correct') ORDER BY generation,record_id"
    } else {
        "SELECT c.target_kind,c.target_id,c.action,c.record_id,c.change_json
         FROM lifecycle_projection_dirty d CROSS JOIN lifecycle_changes c
         ON c.target_kind=d.kind AND c.target_id=d.target_id
         WHERE c.active=1 AND c.action IN ('archive','exclude','correct') ORDER BY c.generation,c.record_id"
    }, ())?;
    if let Some(snapshot) = initial.filter(|_| full && !db.emit_delta && changes.is_empty()) {
        if db
            .conn
            .prepare_cached(
                "SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM lifecycle_sources LIMIT 1 OFFSET 1)
             AND NOT EXISTS (SELECT 1 FROM lifecycle_legacy)
             AND NOT EXISTS (SELECT 1 FROM entities)
             AND NOT EXISTS (SELECT 1 FROM relations)",
            )?
            .exists(())?
        {
            snapshot.publish(db, install)?;
            invalidate(db)?;
            return Ok(false);
        }
    }
    if install {
        install_projection(db)?;
    }
    let mut hidden = HashSet::new();
    let mut corrections: HashMap<Key, Vec<&Value>> = HashMap::new();
    for row in &changes {
        let key = (column(row, "target_kind")?, column(row, "target_id")?);
        if row["action"] == "correct" {
            corrections.entry(key).or_default().push(row);
        } else {
            hidden.insert(key);
        }
    }

    let mut evidence = evidence_rows(
        db,
        if full {
            "SELECT e.kind,e.target_id,e.source_id,e.revision,e.payload,s.location,s.scope_id,s.source_channel
         FROM lifecycle_sources s CROSS JOIN lifecycle_evidence e ON e.source_id=s.source_id
             AND substr(e.source_id,-12)=substr(s.source_id,-12)
         WHERE e.active=1 AND NOT EXISTS (
             SELECT 1 FROM lifecycle_changes c WHERE c.target_kind='source' AND c.target_id=s.source_id
             AND c.active=1 AND c.action IN ('archive','exclude'))"
        } else {
            "SELECT e.kind,e.target_id,e.source_id,e.revision,e.payload,s.location,s.scope_id,s.source_channel
         FROM lifecycle_projection_dirty d CROSS JOIN lifecycle_evidence e USING(kind,target_id)
         JOIN lifecycle_sources s ON s.source_id=e.source_id
         WHERE e.active=1
         AND substr(CAST(e.target_id AS BLOB),-8)=substr(CAST(d.target_id AS BLOB),-8)
         AND substr(CAST(e.target_id AS BLOB),-16)=substr(CAST(d.target_id AS BLOB),-16)
         AND NOT EXISTS (
             SELECT 1 FROM lifecycle_changes c WHERE c.target_kind='source' AND c.target_id=e.source_id
             AND c.active=1 AND c.action IN ('archive','exclude'))"
        },
    )?;
    // Sort references, not SQLite records carrying the full payload and provenance.
    let mut ordered: Vec<_> = evidence.iter_mut().collect();
    ordered.sort_by(|(a, _), (b, _)| {
        if Rc::ptr_eq(&a.origin, &b.origin) {
            a.target.cmp(&b.target)
        } else {
            (&a.origin.source, &a.target).cmp(&(&b.origin.source, &b.target))
        }
    });
    let mut legacy_rows = evidence_rows(
        db,
        if full {
            "SELECT kind,target_id,'legacy:unattributed',0,payload,'',NULL,NULL
         FROM lifecycle_legacy ORDER BY rowid"
        } else {
            "SELECT kind,target_id,'legacy:unattributed',0,payload,'',NULL,NULL
         FROM lifecycle_projection_dirty d CROSS JOIN lifecycle_legacy l USING(kind,target_id)
         ORDER BY l.rowid"
        },
    )?;
    // Preserve first encounter order for history, but give unattributed evidence
    // precedence within its target even when other sources also support it.
    let mut positions = HashMap::new();
    let mut groups: Vec<(Key, Vec<(&Evidence, Value)>)> = Vec::new();
    for (row, raw) in ordered.into_iter().chain(&mut legacy_rows) {
        let legacy = row.revision == 0;
        let key = (row.kind.as_str(), row.target.as_str());
        let excluded = hidden.contains(&key);
        let mut payload = if legacy || excluded {
            parse(&std::mem::take(raw))?
        } else {
            Value::String(std::mem::take(raw))
        };
        if legacy {
            let fields = payload
                .as_object_mut()
                .ok_or_else(|| invalid("invalid legacy payload"))?;
            let origin = Rc::get_mut(&mut row.origin).unwrap();
            origin.scope = fields
                .remove("scope_id")
                .ok_or_else(|| invalid("missing legacy scope_id"))?;
            origin.channel = fields
                .remove("source_channel")
                .ok_or_else(|| invalid("missing legacy source_channel"))?;
        }
        if excluded {
            continue;
        }
        let index = *positions.entry(key).or_insert_with(|| {
            groups.push((key, Vec::with_capacity(1)));
            groups.len() - 1
        });
        if legacy {
            groups[index].1.insert(0, (row, payload));
        } else {
            groups[index].1.push((row, payload));
        }
    }
    let mut visible = HashSet::new();
    for &(kind, id) in positions.keys() {
        if kind == "entity" {
            visible.insert(id);
        }
    }

    drop(positions);
    let mut reviews = Reviews::default();
    let mut entities = Vec::with_capacity(visible.len());
    let mut relations = Vec::with_capacity(groups.len() - visible.len());
    for (key, mut items) in groups {
        for (row, payload) in &mut items {
            if row.revision != 0 {
                *payload = parse(payload.as_str().unwrap())?;
            }
        }
        let edits = corrections.get(&key).map(Vec::as_slice).unwrap_or_default();
        let payload = merge(key, &mut items, edits, &mut reviews)?;
        if let Identity::Relation { source, target, .. } = &payload.identity {
            if endpoints_visible(db, [source, target], &visible, full)? {
                relations.push((key.1, payload));
            } else {
                block(db, key.1, [source, target])?;
            }
        } else {
            entities.push((key.1, payload));
        }
    }
    // Historical reviews are append-only. Current review membership is per
    // target: resolving one claim cannot clear another claim's disagreement.
    db.many(
        "INSERT INTO lifecycle_projection_review VALUES (?,?,?)",
        reviews.sources.into_iter().collect(),
    )?;
    db.exec(
        if full {
            "UPDATE lifecycle_sources SET state='review' WHERE state='applied' AND source_id IN (
            SELECT source_id FROM lifecycle_projection_review)"
        } else {
            "UPDATE lifecycle_sources SET state='review' WHERE state='applied' AND source_id IN (
            SELECT p.source_id FROM lifecycle_projection_dirty d
            CROSS JOIN lifecycle_projection_review p USING(kind,target_id))"
        },
        (),
    )?;
    let review = db
        .one("SELECT 1 FROM lifecycle_projection_review LIMIT 1", ())?
        .is_some();
    db.execute_many(
        "INSERT INTO lifecycle_reviews (record_id,source_id,revision,detail) VALUES (?,?,?,?)
         ON CONFLICT(record_id,source_id,revision) DO NOTHING",
        reviews.details,
    )?;
    publish(db, &entities, &relations, &visible, full)?;
    invalidate(db)?;
    Ok(review)
}

fn invalidate(db: &Db<'_>) -> WriteResult<()> {
    for row in db.all(
        "SELECT name FROM sqlite_master WHERE type='table' AND name IN ('search_cache','embeddings')",
        (),
    )? {
        if row["name"] == "search_cache" {
            db.exec("DELETE FROM search_cache", ())?;
        } else {
            db.exec(
                "DELETE FROM embeddings WHERE entity_id IN (
                    SELECT target_id FROM lifecycle_projection_dirty WHERE kind='entity')",
                (),
            )?;
        }
    }
    // An unconditional DELETE dirties even an empty root, forcing WAL replay.
    if db
        .conn
        .prepare_cached("SELECT 1 FROM lifecycle_projection_dirty")?
        .exists(())?
    {
        db.exec("DELETE FROM lifecycle_projection_dirty", ())?;
    }
    Ok(())
}

fn next_version(old: &Value) -> WriteResult<i64> {
    old["version"]
        .as_i64()
        .and_then(|v| v.checked_add(1))
        .ok_or_else(|| invalid("invalid graph version"))
}

fn changed<'a>(
    old: Option<&'a Value>,
    payload: &Projected<'_>,
    generation: i64,
    timestamp: &'a str,
) -> WriteResult<Option<(i64, &'a str, bool)>> {
    let Some(old) = old else {
        return Ok(Some((generation, timestamp, false)));
    };
    let properties_only = old["scope_id"] == payload.origin.scope
        && old["source_channel"] == payload.origin.channel
        && match &payload.identity {
            Identity::Entity { kind, name } => old["type"] == *kind && old["name"] == *name,
            Identity::Relation {
                source,
                target,
                kind,
            } => {
                old["source_id"] == *source
                    && old["target_id"] == *target
                    && old["relation_type"] == *kind
            }
        };
    if properties_only && old["properties"] == payload.properties.as_ref() {
        return Ok(None);
    }
    Ok(Some((
        next_version(old)?,
        column(old, "created_at")?,
        properties_only,
    )))
}

// Entity and relation upserts bind the same nine SQL types in the same order.
type GraphRow<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    i64,
    Option<&'a str>,
    &'a str,
);

fn upsert_graph(db: &Db<'_>, sql: &str, rows: Vec<GraphRow<'_>>) -> WriteResult<()> {
    if rows.len() < 16 {
        return db.many(sql, rows);
    }
    upsert_batches(db, sql, &rows)
}

fn upsert_batches(db: &Db<'_>, sql: &str, mut pending: &[GraphRow<'_>]) -> WriteResult<()> {
    use rusqlite::{limits::Limit, params_from_iter, ToSql};

    // Each trigger-bearing statement journals dirty index pages for statement rollback.
    // Share that work across rows, without retaining large statements in the watcher cache.
    let variables = db.conn.limit(Limit::SQLITE_LIMIT_VARIABLE_NUMBER) as usize;
    let limit = (variables / 9).clamp(1, 1024);
    while !pending.is_empty() {
        let width = pending.len().min(limit);
        let extra = "(?,?,?,?,?,?,?,?,?),".repeat(width - 1);
        let batch_sql = sql.replacen("VALUES ", &format!("VALUES {extra}"), 1);
        let mut stmt = db.conn.prepare(&batch_sql)?;
        let mut batches = pending.chunks_exact(width);
        for batch in &mut batches {
            let params = batch.iter().flat_map(
                |(a, b, c, d, e, f, version, scope, channel)| -> [&dyn ToSql; 9] {
                    [a, b, c, d, e, f, version, scope, channel]
                },
            );
            if stmt.execute(params_from_iter(params))? != batch.len() {
                return Err(invalid("incomplete lifecycle batch"));
            }
        }
        pending = batches.remainder();
    }
    Ok(())
}

fn publish(
    db: &Db<'_>,
    entities: &[(&str, Projected<'_>)],
    relations: &[(&str, Projected<'_>)],
    visible: &HashSet<&str>,
    full: bool,
) -> WriteResult<()> {
    let edges = db.all(
        if full {
            "SELECT r.*,m.kind AS managed,m.scope_id AS managed_scope
         FROM relations r LEFT JOIN lifecycle_managed m ON m.kind='relation' AND m.target_id=r.id"
        } else {
            "SELECT r.*,m.kind AS managed,m.scope_id AS managed_scope
         FROM lifecycle_projection_dirty d CROSS JOIN relations r ON r.id=d.target_id
         LEFT JOIN lifecycle_managed m ON m.kind='relation' AND m.target_id=r.id
         WHERE d.kind='relation'"
        },
        (),
    )?;
    let mut old_edges = BTreeMap::new();
    for row in &edges {
        let id = column(row, "id")?;
        let endpoints = [column(row, "source_id")?, column(row, "target_id")?];
        if !endpoints_visible(db, endpoints, visible, full)? {
            // Newly dependent legacy edges need independent evidence for a later restore.
            if row["managed"].is_null() || row["managed_scope"] != row["scope_id"] {
                db.enroll("relation", id, row["scope_id"].as_str())?;
                block(db, id, endpoints)?;
            }
        } else if row["managed"].is_null() {
            continue;
        }
        old_edges.insert(id, row);
    }
    let nodes = db.all(if full {
        "SELECT e.* FROM entities e JOIN lifecycle_managed m ON m.kind='entity' AND m.target_id=e.id"
    } else {
        "SELECT e.* FROM lifecycle_projection_dirty d CROSS JOIN lifecycle_managed m USING(kind,target_id)
         CROSS JOIN entities e ON e.id=d.target_id WHERE d.kind='entity'"
    }, ())?;
    let mut old_nodes = BTreeMap::new();
    for row in &nodes {
        old_nodes.insert(column(row, "id")?, row);
    }

    let timestamp = now();
    let at = timestamp.as_str();
    let generation = db.generation()?;
    let new_nodes = entities.len().saturating_sub(old_nodes.len());
    let mut entity_rows = Vec::with_capacity(new_nodes);
    let mut entity_updates = Vec::new();
    let mut history = Vec::with_capacity(new_nodes);
    for &(id, ref data) in entities {
        let Some((version, created, properties_only)) =
            changed(old_nodes.remove(id), data, generation, at)?
        else {
            continue;
        };
        let Identity::Entity { kind, name } = &data.identity else {
            unreachable!()
        };
        let (kind, name, props) = (kind.as_str(), name.as_str(), data.properties.as_ref());
        history.push((id, kind, name, props, at, "projected", version));
        let row = (
            id,
            kind,
            name,
            props,
            created,
            at,
            version,
            data.origin.scope.as_str(),
            data.origin.channel()?,
        );
        if properties_only {
            entity_updates.push(row);
        } else {
            entity_rows.push(row);
        }
    }
    let mut relation_rows = Vec::with_capacity(relations.len().saturating_sub(old_edges.len()));
    let mut relation_updates = Vec::new();
    let mut pairs = Vec::new();
    for &(id, ref data) in relations {
        let old = old_edges.remove(id);
        let Some((version, created, properties_only)) = changed(old, data, generation, at)? else {
            continue;
        };
        let Identity::Relation {
            source,
            target,
            kind,
        } = &data.identity
        else {
            unreachable!()
        };
        let (source, target, props) = (source.as_str(), target.as_str(), data.properties.as_ref());
        if db.emit_delta && !full {
            pairs.push(("edge", source, target));
            if let Some(edge) = old {
                if edge["source_id"] != source || edge["target_id"] != target {
                    pairs.push((
                        "edge",
                        column(edge, "source_id")?,
                        column(edge, "target_id")?,
                    ));
                }
            }
        }
        let row = (
            id,
            source,
            target,
            kind.as_str(),
            props,
            created,
            version,
            data.origin.scope.as_str(),
            data.origin.channel()?,
        );
        if properties_only {
            relation_updates.push(row);
        } else {
            relation_rows.push(row);
        }
    }

    if db.emit_delta {
        // Keep the committed delta connection-local, outside the replayable job
        // payload. Both endpoints of a rewired or removed edge must be refreshed.
        db.exec(
            "CREATE TEMP TABLE IF NOT EXISTS lifecycle_projection_delta(
            kind TEXT, first TEXT, second TEXT, PRIMARY KEY(kind,first,second)) WITHOUT ROWID",
            (),
        )?;
        db.exec("DELETE FROM temp.lifecycle_projection_delta", ())?;
        if full {
            db.write_one(
                "INSERT INTO temp.lifecycle_projection_delta VALUES ('full','','')",
                (),
            )?;
        } else {
            const DELTA: &str =
                "INSERT OR IGNORE INTO temp.lifecycle_projection_delta VALUES (?,?,?)";
            db.execute_many(
                DELTA,
                history
                    .iter()
                    .map(|r| ("node", r.0, ""))
                    .chain(old_nodes.keys().map(|id| ("node", *id, "")))
                    .collect(),
            )?;
            for edge in old_edges.values() {
                pairs.push((
                    "edge",
                    column(edge, "source_id")?,
                    column(edge, "target_id")?,
                ));
            }
            db.execute_many(DELTA, pairs)?;
        }
    }

    // Only previously managed rows absent from the new projection remain.
    db.many(
        "DELETE FROM relations WHERE id=?",
        old_edges.into_keys().map(|id| (id,)).collect(),
    )?;
    const HISTORY: &str = "INSERT INTO entity_history
        (entity_id,type,name,properties,changed_at,change_type,version) VALUES (?,?,?,?,?,?,?)";
    let retiring = !old_nodes.is_empty();
    let incremental_nodes = !full && (retiring || !history.is_empty());
    let mut inactive = Vec::with_capacity(old_nodes.len());
    for (&id, &row) in &old_nodes {
        inactive.push((
            id,
            column(row, "type")?,
            column(row, "name")?,
            row["properties"].as_str(),
            at,
            "inactive",
            next_version(row)?,
        ));
    }
    db.many(HISTORY, inactive)?;
    db.many(
        "DELETE FROM entities WHERE id=?",
        old_nodes.into_keys().map(|id| (id,)).collect(),
    )?;
    // Finish the initial FTS merge before history and relations reuse its freed pages.
    // Never force a full compaction of an existing graph on an incremental save.
    const UPSERT_ENTITY: &str =
        "INSERT INTO entities (id,type,name,properties,created_at,updated_at,version,scope_id,source_channel)
         VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET type=excluded.type,name=excluded.name,
         properties=excluded.properties,updated_at=excluded.updated_at,version=excluded.version,
         scope_id=excluded.scope_id,source_channel=excluded.source_channel,content_hash=NULL";
    if full && nodes.is_empty() && bulk_fts(db, entity_rows.len())? {
        let (bulk, tail) = entity_rows.split_at(entity_rows.len() - FTS_TAIL);
        upsert_batches(db, UPSERT_ENTITY, bulk)?;
        finish_bulk_fts(db, |i| db.write_one(UPSERT_ENTITY, tail[i]))?;
        drop(entity_rows);
    } else {
        upsert_graph(db, UPSERT_ENTITY, entity_rows)?;
    }
    // Naming unchanged indexed columns in SET still makes SQLite maintain their B-trees.
    // Every row exists, so each upsert updates. Batches share one FTS5 flush per
    // statement instead of writing a tiny segment for every shifted line number.
    upsert_graph(
        db,
        "INSERT INTO entities (id,type,name,properties,created_at,updated_at,version,scope_id,source_channel)
         VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET properties=excluded.properties,
         updated_at=excluded.updated_at,version=excluded.version,content_hash=NULL",
        entity_updates,
    )?;
    if incremental_nodes && has_fts(db)? {
        // Sample both parities: observe + apply advances by two, approvals by one.
        let scheduled = generation % 4 < 2;
        if scheduled {
            // Fit two new FTS blocks per 4 KiB leaf without rebuilding existing segments.
            db.exec(
                "INSERT INTO main.entity_fts(entity_fts,rank)
                 SELECT 'pgsz',1984 WHERE NOT EXISTS (
                     SELECT 1 FROM main.entity_fts_config WHERE k!='version')
                 AND (SELECT page_size FROM pragma_page_size)=4096",
                (),
            )?;
        }
        // FTS5 §9.2.2: skip the cookie and inspect only single-byte counts.
        // Deletions leave postings to retire. Reserve one block of the merge
        // budget on these saves; on deep runs start draining one segment earlier.
        db.exec(
            "INSERT INTO main.entity_fts(entity_fts,rank)
             SELECT 'merge',CASE WHEN NOT packed THEN 24
                                 WHEN levels BETWEEN x'02' AND x'03'
                                      AND segments BETWEEN x'01' AND x'0a' THEN 18
                                 WHEN levels BETWEEN x'02' AND x'05' THEN 23-?2 ELSE 20 END
             FROM (
                 SELECT substr(block,5,1) AS levels,substr(block,6,1) AS segments,
                        EXISTS(SELECT 1 FROM main.entity_fts_config WHERE k='pgsz' AND v=1984) AS packed
                 FROM main.entity_fts_data WHERE id=10
             )
             WHERE NOT EXISTS (
                 SELECT 1 FROM main.entity_fts_config WHERE k IN ('automerge','crisismerge','usermerge'))
             AND (?1 OR (packed AND levels BETWEEN x'03' AND x'05' AND segments BETWEEN x'07' AND x'7f'))
             AND NOT (packed AND levels=x'02' AND segments BETWEEN x'01' AND x'09')
             AND NOT (packed AND levels BETWEEN x'04' AND x'05' AND segments BETWEEN x'01' AND x'06')
             AND NOT (levels BETWEEN x'06' AND x'7f' AND segments BETWEEN x'01'
                      AND CASE WHEN packed AND ?2 THEN x'0a' ELSE x'0b' END)",
            (scheduled, retiring),
        )?;
    }
    db.many(HISTORY, history)?;
    upsert_graph(
        db,
        "INSERT INTO relations (id,source_id,target_id,relation_type,properties,created_at,version,scope_id,source_channel)
         VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET properties=excluded.properties,version=excluded.version",
        relation_updates,
    )?;
    // On an empty table, a sorted build packs endpoint indexes more tightly and
    // avoids journaling their random page splits for every batch. Only touch
    // the stock definitions, in the same transaction as the inserts.
    let rebuild = if full && edges.is_empty() && relation_rows.len() >= 1024 {
        db.conn
            .prepare_cached(
                "SELECT (SELECT sql FROM sqlite_master WHERE name='lifecycle_project_pair'
                 AND NOT EXISTS (SELECT 1 FROM relations)
                 AND EXISTS (SELECT 1 FROM sqlite_master WHERE name='idx_relations_target'
                     AND sql='CREATE INDEX idx_relations_target ON relations(target_id)'))",
            )?
            .query_row((), |r| {
                let sql = r.get_ref(0)?;
                Ok([PAIR, PREVIOUS_PAIR, WIDE_PAIR]
                    .into_iter()
                    .find(|key| sql == rusqlite::types::ValueRef::Text(key.as_bytes())))
            })?
    } else {
        None
    };
    if rebuild.is_some() {
        db.batch("DROP INDEX main.idx_relations_target; DROP INDEX main.lifecycle_project_pair;")?;
    }
    upsert_graph(
        db,
        "INSERT INTO relations (id,source_id,target_id,relation_type,properties,created_at,version,scope_id,source_channel)
         VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET properties=excluded.properties,version=excluded.version,
         source_id=excluded.source_id,target_id=excluded.target_id,relation_type=excluded.relation_type,
         scope_id=excluded.scope_id,source_channel=excluded.source_channel",
        relation_rows,
    )?;
    if let Some(pair) = rebuild {
        db.batch("CREATE INDEX main.idx_relations_target ON relations(target_id)")?;
        db.batch(pair)?;
    }
    Ok(())
}
