//! The v1 lifecycle index is a single snapshot, never an input to the graph.
use super::*;
use crate::graph_common::{VISIBLE_ENTITY, VISIBLE_RELATIONS};
use indexmap::IndexMap;
use rusqlite::{types::ValueRef, Row};
use serde::ser::{Error, Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::value::RawValue;
use std::io::Write;

pub(super) struct Snapshot {
    pub text: String,
    pub generation: i64,
    pub entities: usize,
    pub relations: usize,
}

// Python's pretty printer preserves stored key order, including in legacy nested
// properties. Do not enable serde_json/preserve_order globally: job hashes sort keys.
struct Property<'a>(&'a str, usize);

impl Serialize for Property<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(raw, depth) = *self;
        if depth >= 128 {
            return Err(S::Error::custom("wiki property nesting limit exceeded"));
        }
        match raw.as_bytes().first() {
            Some(b'{') => {
                let map: IndexMap<String, &RawValue> =
                    serde_json::from_str(raw).map_err(S::Error::custom)?;
                serializer.collect_map(
                    map.into_iter()
                        .map(|(key, v)| (key, Property(v.get(), depth + 1))),
                )
            }
            Some(b'[') => {
                let items: Vec<&RawValue> = serde_json::from_str(raw).map_err(S::Error::custom)?;
                serializer.collect_seq(items.into_iter().map(|v| Property(v.get(), depth + 1)))
            }
            _ => {
                let mut value: Value = serde_json::from_str(raw).map_err(S::Error::custom)?;
                normalize_numbers(&mut value).map_err(S::Error::custom)?;
                value.serialize(serializer)
            }
        }
    }
}

struct GraphRow<'a>(&'a Row<'a>);

impl Serialize for GraphRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let row = self.0;
        let columns = row.as_ref().column_count();
        let mut map = serializer.serialize_map(Some(columns))?;
        for i in 0..columns {
            let name = row.as_ref().column_name(i).map_err(S::Error::custom)?;
            let value = row.get_ref(i).map_err(S::Error::custom)?;
            if name == "properties" {
                let raw = value
                    .as_str_or_null()
                    .map_err(S::Error::custom)?
                    .filter(|s| !s.is_empty())
                    .unwrap_or("{}");
                map.serialize_entry(name, &Property(raw.trim(), 0))?;
                continue;
            }
            match value {
                ValueRef::Null => map.serialize_entry(name, &())?,
                ValueRef::Integer(n) => map.serialize_entry(name, &n)?,
                ValueRef::Real(n) => map.serialize_entry(name, &n)?,
                ValueRef::Text(s) => {
                    map.serialize_entry(name, std::str::from_utf8(s).map_err(S::Error::custom)?)?
                }
                ValueRef::Blob(_) => return Err(S::Error::custom("binary column in wiki row")),
            }
        }
        map.end()
    }
}

fn json_error(err: serde_json::Error) -> WriteError {
    invalid(format!("invalid wiki JSON: {err}"))
}

impl Db<'_> {
    pub(super) fn render_wiki(&self, database_key: &str) -> WriteResult<Snapshot> {
        // Keep generation, nodes and visible endpoints on one committed WAL snapshot.
        let tx = self.conn.unchecked_transaction()?;
        let generation = self.generation()?;
        let mut out = Vec::new();
        write!(out, "---\npage_type: lifecycle-index\ngraph_generation: {generation}\ngraph_database: {database_key}\n---\n\n\
            # Mnemosyne current knowledge\n\n<!-- MNEMOSYNE:GENERATED:START -->\n\n\
            This is a derived snapshot, not an independent source. Validate graph_generation\n\
            against the database before retrieval. Use graph queries while wiki_dirty is true.\n\n\
            User notes, corrections and visibility records are canonical in SQLite.\n\n")?;
        let mut entities = 0;
        let mut nodes = tx.prepare(&format!(
            "SELECT e.* FROM entities e WHERE {VISIBLE_ENTITY} ORDER BY e.type,e.name,e.id"
        ))?;
        let mut rows = nodes.query(())?;
        while let Some(row) = rows.next()? {
            let name = row
                .get_ref("name")?
                .as_str()
                .map_err(|e| invalid(e.to_string()))?;
            write!(out, "## {name}\n\n```json\n")?;
            serde_json::to_writer_pretty(&mut out, &GraphRow(row)).map_err(json_error)?;
            out.extend_from_slice(b"\n```\n\n");
            entities += 1;
        }
        out.extend_from_slice(b"## Relations\n\n```json\n");
        let mut relations = 0;
        let mut edges = tx.prepare(&format!("SELECT r.* {VISIBLE_RELATIONS} ORDER BY r.id"))?;
        let mut rows = edges.query(())?;
        let mut json = serde_json::Serializer::pretty(&mut out);
        let mut seq = json.serialize_seq(None).map_err(json_error)?;
        while let Some(row) = rows.next()? {
            seq.serialize_element(&GraphRow(row)).map_err(json_error)?;
            relations += 1;
        }
        SerializeSeq::end(seq).map_err(json_error)?;
        out.extend_from_slice(b"\n```\n\n<!-- MNEMOSYNE:GENERATED:END -->\n");
        let text = String::from_utf8(out).map_err(|e| invalid(e.to_string()))?;
        Ok(Snapshot {
            text,
            generation,
            entities,
            relations,
        })
    }
}
