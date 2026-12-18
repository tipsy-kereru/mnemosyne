//! The source row commits the manifest and graph digests. File rows own the variable-size data.
use super::*;
use rusqlite::types::ValueRef;
use std::borrow::Cow;
use std::ops::Bound::{Included, Unbounded};

// Leave room for the key, hashes and stamp below a 4 KiB index page's local payload limit.
const INLINE_BYTES: usize = 640;

// SQLite TEXT is the original JSON format; BLOB is zlib. Never inflate unbounded cache data.
const MAX_INFLATED_BYTES: usize = 16 * 1024 * 1024;

pub(super) const LARGE_BLOB: usize = 32 * 1024;

// Estimate verification work from the borrowed row, without a size query or trial inflate.
pub(super) fn costly_parse(value: ValueRef<'_>) -> bool {
    match value {
        ValueRef::Blob(zlib) => zlib.len() >= LARGE_BLOB,
        ValueRef::Text(json) => json.len() >= 512 * 1024,
        _ => false,
    }
}

pub(super) fn decode_facts(value: ValueRef<'_>) -> Option<Cow<'_, str>> {
    match value {
        ValueRef::Text(raw) => Some(Cow::Borrowed(std::str::from_utf8(raw).ok()?)),
        ValueRef::Blob(raw) => {
            let bytes =
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, MAX_INFLATED_BYTES)
                    .ok()?;
            Some(Cow::Owned(String::from_utf8(bytes).ok()?))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
struct Header {
    go_module: Option<String>,
    cross_file_calls: usize,
    graph_digest: String,
}

impl Manifest {
    fn legacy_hash(&self) -> WriteResult<String> {
        let mut digest = Sha256::new();
        serde_json::to_writer(&mut digest, self).map_err(|e| invalid(e.to_string()))?;
        Ok(format!("{:x}", digest.finalize()))
    }
}

impl Checkpoint {
    pub(super) fn digest_graph(&mut self) -> WriteResult<String> {
        // SHA-256 of [sorted_edges,call_count]. A rename can change only the count.
        if self.edge_hash.is_none() {
            let mut prefix = Sha256::new();
            prefix.update(b"[");
            serde_json::to_writer(&mut prefix, &self.edges).map_err(|e| invalid(e.to_string()))?;
            self.edge_hash = Some(prefix);
        }
        let mut digest = self.edge_hash.clone().unwrap();
        digest.update(b",");
        serde_json::to_writer(&mut digest, &self.cross_file_calls)
            .map_err(|e| invalid(e.to_string()))?;
        digest.update(b"]");
        Ok(format!("{:x}", digest.finalize()))
    }
}

impl Db<'_> {
    fn has_dependencies(&self) -> WriteResult<bool> {
        Ok(self.conn.prepare_cached(
            "SELECT 1 FROM pragma_table_info('lifecycle_project_files') WHERE name='dependencies'"
        )?.exists(())?)
    }

    pub(super) fn load_checkpoint(
        &self,
        sid: &str,
        row: &Value,
        cache: &mut Checkpoint,
        verified_files: &mut usize,
    ) -> WriteResult<Option<Stamps>> {
        if row["ontology_version"] != ONTOLOGY {
            return Ok(None);
        }
        let mut expected_graph = None;
        let sql = match row["extractor_version"].as_str() {
            Some(FLAT_EXTRACTOR | EXTRACTOR) => {
                let Ok(header) = serde_json::from_str::<Header>(text(row, "checkpoint")?) else {
                    return Ok(None);
                };
                if !self.has_dependencies()? {
                    return Ok(None);
                }
                cache.manifest.go_module = header.go_module;
                cache.cross_file_calls = header.cross_file_calls;
                expected_graph = Some(header.graph_digest);
                "SELECT path,content_hash,stamp,dependencies FROM lifecycle_project_files WHERE source_id=? ORDER BY path"
            }
            Some(INLINE_EXTRACTOR | FILE_EXTRACTOR) => {
                *cache = serde_json::from_str(text(row, "checkpoint")?)
                    .map_err(|e| invalid(format!("invalid project checkpoint: {e}")))?;
                *verified_files = cache.manifest.hashes.len();
                if row["content_hash"] != cache.manifest.legacy_hash()? {
                    return Err(invalid("inconsistent project checkpoint"));
                }
                if row["extractor_version"] == INLINE_EXTRACTOR {
                    return Ok(cache
                        .files
                        .keys()
                        .eq(cache.manifest.hashes.keys())
                        .then(Stamps::new));
                }
                if !crate::graph_common::table_exists(self.conn, "lifecycle_project_files")? {
                    return Ok(None);
                }
                "SELECT path,content_hash,stamp FROM lifecycle_project_files WHERE source_id=? ORDER BY path"
            }
            _ => return Ok(None),
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query([sid])?;
        let mut stamps = Stamps::new();
        while let Some(file) = rows.next()? {
            let path: String = file.get(0)?;
            let hash = file
                .get_ref(1)?
                .as_str()
                .map_err(|_| invalid("invalid file hash"))?;
            if expected_graph.is_some() {
                cache.manifest.hashes.insert(path.clone(), hash.to_owned());
                let Ok(providers) = file.get_ref(3)?.as_str_or_null() else {
                    return Ok(None);
                };
                if let Some(raw) = providers {
                    let Ok(targets) = serde_json::from_str::<Vec<String>>(raw) else {
                        return Ok(None);
                    };
                    if targets.is_empty() || targets.windows(2).any(|pair| pair[0] >= pair[1]) {
                        return Ok(None);
                    }
                    for target in targets {
                        cache.edges.insert((path.clone(), target));
                    }
                }
            } else if cache.manifest.hashes.get(&path).map(String::as_str) != Some(hash) {
                return Ok(None);
            }
            stamps.insert(path, file.get(2)?);
        }
        if let Some(expected) = expected_graph {
            *verified_files = cache.manifest.hashes.len();
            let hash = if row["extractor_version"] == EXTRACTOR {
                cache.project_hash(None)?.0
            } else {
                cache.manifest.legacy_hash()?
            };
            if row["content_hash"] != hash || expected != cache.digest_graph()? {
                return Ok(None);
            }
        }
        Ok((stamps.len() == cache.manifest.hashes.len()).then_some(stamps))
    }

    // Parse failures keyed by content hash. Derived data: a missing or stale row only
    // costs one more parse, so older writers may ignore the table.
    pub(super) fn load_skipped(&self, sid: &str) -> WriteResult<Known> {
        if !crate::graph_common::table_exists(self.conn, "lifecycle_project_skipped")? {
            return Ok(Known::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT path,content_hash,error FROM lifecycle_project_skipped
             WHERE source_id=? AND parser=?",
        )?;
        let rows = stmt.query_map((sid, PARSER_ID), |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // `only` limits the rewrite to files a direct scan visited.
    pub(super) fn save_skipped(
        &self,
        sid: &str,
        only: Option<&BTreeSet<String>>,
        skipped: &Skips,
    ) -> WriteResult<()> {
        if !crate::graph_common::table_exists(self.conn, "lifecycle_project_skipped")? {
            self.batch(
                "CREATE TABLE IF NOT EXISTS lifecycle_project_skipped (
                    source_id TEXT NOT NULL, path TEXT NOT NULL, parser TEXT NOT NULL,
                    content_hash TEXT NOT NULL, error TEXT NOT NULL,
                    PRIMARY KEY(source_id,path)) WITHOUT ROWID",
            )?;
        }
        match only {
            None => {
                self.exec(
                    "DELETE FROM lifecycle_project_skipped WHERE source_id=?",
                    [sid],
                )?;
            }
            Some(paths) => {
                for path in paths {
                    self.exec(
                        "DELETE FROM lifecycle_project_skipped WHERE source_id=? AND path=?",
                        (sid, path),
                    )?;
                }
            }
        }
        for (path, (hash, error)) in skipped {
            if let Some(hash) = hash {
                self.write_one(
                    "INSERT INTO lifecycle_project_skipped VALUES (?,?,?,?,?)",
                    (sid, path, PARSER_ID, hash, error),
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn save_project_files(
        &self,
        sid: &str,
        cache: &Checkpoint,
        stamps: &Stamps,
        edits: &[FileEdit],
        removed: &BTreeSet<String>,
        reset: bool,
        upgrade: bool,
        mut rewired: BTreeSet<String>,
    ) -> WriteResult<()> {
        if reset {
            self.batch(
                "CREATE TABLE IF NOT EXISTS lifecycle_project_files (
                source_id TEXT NOT NULL, path TEXT NOT NULL, content_hash TEXT NOT NULL,
                stamp TEXT, dependencies TEXT, digest TEXT NOT NULL, facts TEXT NOT NULL,
                PRIMARY KEY(source_id,path)) WITHOUT ROWID",
            )?;
        }
        if reset || !crate::graph_common::table_exists(self.conn, "lifecycle_project_facts")? {
            // Empty text is not a valid serialized parse. Older writers rebuild on a digest miss.
            self.batch(
                "CREATE TABLE IF NOT EXISTS lifecycle_project_facts (
                    source_id TEXT NOT NULL, path TEXT NOT NULL, facts TEXT NOT NULL,
                    PRIMARY KEY(source_id,path));
                 CREATE TRIGGER IF NOT EXISTS lifecycle_facts_delete AFTER DELETE ON lifecycle_project_files
                 WHEN OLD.facts='' BEGIN
                    DELETE FROM lifecycle_project_facts WHERE source_id=OLD.source_id AND path=OLD.path;
                 END;
                 CREATE TRIGGER IF NOT EXISTS lifecycle_facts_inline AFTER UPDATE OF facts ON lifecycle_project_files
                 WHEN OLD.facts='' AND NEW.facts<>'' BEGIN
                    DELETE FROM lifecycle_project_facts WHERE source_id=OLD.source_id AND path=OLD.path;
                 END;",
            )?;
        }
        if reset {
            self.exec(
                "DELETE FROM lifecycle_project_files WHERE source_id=?",
                [sid],
            )?;
            // The metadata table itself may have been lost.
            self.exec(
                "DELETE FROM lifecycle_project_facts WHERE source_id=?",
                [sid],
            )?;
        } else {
            for path in removed {
                self.write_one(
                    "DELETE FROM lifecycle_project_files WHERE source_id=? AND path=?",
                    (sid, path),
                )?;
            }
        }
        if (reset || upgrade) && !self.has_dependencies()? {
            self.batch("ALTER TABLE lifecycle_project_files ADD COLUMN dependencies TEXT")?;
        } else if upgrade {
            // A v2 writer ignores this column. Never reuse an adjacency list it left behind.
            self.exec("UPDATE lifecycle_project_files SET dependencies=NULL WHERE source_id=? AND dependencies IS NOT NULL", [sid])?;
        }
        if upgrade {
            rewired.extend(cache.edges.iter().map(|(from, _)| from.clone()));
        }
        let mut lower = (String::new(), String::new());
        let mut targets: Vec<&str> = Vec::new();
        let mut dependencies = |path: &str| -> WriteResult<Option<String>> {
            path.clone_into(&mut lower.0);
            targets.clear();
            targets.extend(
                cache
                    .edges
                    .range((Included(&lower), Unbounded))
                    .take_while(|(from, _)| from == path)
                    .map(|(_, target)| target.as_str()),
            );
            if targets.is_empty() {
                return Ok(None);
            }
            serde_json::to_string(&targets)
                .map(Some)
                .map_err(|e| invalid(e.to_string()))
        };
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO lifecycle_project_files (source_id,path,content_hash,stamp,digest,facts,dependencies)
             VALUES (?,?,?,?,?,?,?) ON CONFLICT(source_id,path) DO UPDATE SET content_hash=excluded.content_hash,
             stamp=excluded.stamp,digest=excluded.digest,facts=excluded.facts,dependencies=excluded.dependencies"
        )?;
        let mut store = |path: &String| -> WriteResult<()> {
            let facts =
                serde_json::to_string(&cache.files[path]).map_err(|e| invalid(e.to_string()))?;
            let external = facts.len() > INLINE_BYTES;
            if external {
                let packed = (4096..=MAX_INFLATED_BYTES)
                    .contains(&facts.len())
                    .then(|| miniz_oxide::deflate::compress_to_vec_zlib(facts.as_bytes(), 1));
                let payload: &dyn rusqlite::ToSql = match packed.as_ref() {
                    Some(bytes) if bytes.len() < facts.len() => bytes,
                    _ => &facts,
                };
                self.write_one(
                    "INSERT INTO lifecycle_project_facts VALUES (?,?,?)
                     ON CONFLICT(source_id,path) DO UPDATE SET facts=excluded.facts",
                    (sid, path, payload),
                )?;
            }
            if stmt.execute((
                sid,
                path,
                &cache.manifest.hashes[path],
                &stamps[path],
                sha256(&facts),
                if external { "" } else { &facts },
                dependencies(path)?,
            ))? != 1
            {
                return Err(invalid("project file cache write was not applied"));
            }
            rewired.remove(path);
            Ok(())
        };
        if reset {
            cache.files.keys().try_for_each(&mut store)?;
        } else {
            for edit in edits {
                if edit.write_facts {
                    store(&edit.path)?;
                } else {
                    // Move a legacy overflow payload only when this file is first edited.
                    let moved = self.exec(
                        "INSERT INTO lifecycle_project_facts
                         SELECT source_id,path,facts FROM lifecycle_project_files
                         WHERE source_id=? AND path=? AND length(CAST(facts AS BLOB))>?
                         ON CONFLICT(source_id,path) DO UPDATE SET facts=excluded.facts",
                        (sid, &edit.path, INLINE_BYTES),
                    )?;
                    let sql = if moved == 1 {
                        "UPDATE lifecycle_project_files SET content_hash=?,stamp=?,facts='' WHERE source_id=? AND path=?"
                    } else {
                        "UPDATE lifecycle_project_files SET content_hash=?,stamp=? WHERE source_id=? AND path=?"
                    };
                    self.write_one(
                        sql,
                        (
                            &cache.manifest.hashes[&edit.path],
                            &stamps[&edit.path],
                            sid,
                            &edit.path,
                        ),
                    )?;
                }
            }
        }
        for path in rewired {
            self.write_one(
                "UPDATE lifecycle_project_files SET dependencies=? WHERE source_id=? AND path=?",
                (dependencies(&path)?, sid, path),
            )?;
        }
        Ok(())
    }
}
