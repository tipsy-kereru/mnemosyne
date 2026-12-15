//! Project registration and hierarchy edits share the graph's writer and closed lifecycle gate.
use super::*;
use rusqlite::OptionalExtension;

// Positional Scope fields, with metadata left as stored JSON at the Python boundary.
pub(super) type ScopeRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
);

fn timestamp() -> String {
    Utc::now()
        .naive_utc()
        .format("%Y-%m-%dT%H:%M:%S%.6f")
        .to_string()
}

fn required(field: &str, value: &str) -> WriteResult<()> {
    if value.trim().is_empty() {
        return Err(invalid(format!("{field} must be a nonempty string")));
    }
    Ok(())
}

impl Db<'_> {
    pub(super) fn register_project(
        &self,
        hash: &str,
        name: &str,
        path: &str,
        domain: &str,
        metadata: &str,
    ) -> WriteResult<String> {
        required("project_hash", hash)?;
        self.transaction(false, || {
            if let Some(row) = self.one("SELECT scope_id FROM projects WHERE project_hash=?", [hash])? {
                let id = text(&row, "scope_id")?;
                self.validate_scope(Some(id))?;
                return Ok(id.to_owned());
            }
            let (id, _, _, stamp, ..) = self.insert_scope("project", name, None, "auto-detect", metadata)?;
            self.write_one("INSERT INTO projects(project_hash,project_name,project_path,scope_id,domain,created_at,updated_at,metadata)
                 VALUES (?1,?2,?3,?4,?5,?6,?6,?7)", (hash, name, path, &id, domain, &stamp, metadata))?;
            Ok(id)
        })
    }

    #[cfg(feature = "host-sqlite")]
    pub(super) fn project(&self, by: &str, key: &str) -> WriteResult<Option<Value>> {
        let sql = match by {
            "hash" => "SELECT * FROM projects WHERE project_hash=?",
            "name" => "SELECT * FROM projects WHERE project_name=?",
            "path" => "SELECT scope_id FROM projects WHERE project_path=?",
            _ => return Err(invalid("unknown project key")),
        };
        self.one(sql, [key])
    }

    pub(super) fn projects(&self, hash: Option<&str>) -> WriteResult<Vec<Value>> {
        self.all(
            "SELECT p.*,COUNT(e.id) AS entity_count FROM projects p
            LEFT JOIN entities e ON e.scope_id=p.scope_id AND e.source_channel IS NOT 'work-slack'
            WHERE (?1 IS NULL OR p.project_hash=?1) AND NOT EXISTS
              (SELECT 1 FROM scopes s WHERE s.id=p.scope_id AND s.source_channel='work-slack')
            GROUP BY p.project_hash ORDER BY p.updated_at DESC",
            [hash],
        )
    }

    pub(super) fn unregister_project(&self, hash: &str) -> WriteResult<bool> {
        let Some(row) = self.one("SELECT scope_id FROM projects WHERE project_hash=?", [hash])?
        else {
            return Ok(false);
        };
        self.validate_scope(row["scope_id"].as_str())?;
        self.write_one("DELETE FROM projects WHERE project_hash=?", [hash])?;
        Ok(true)
    }

    pub(super) fn migrate_projects(&self) -> WriteResult<usize> {
        self.transaction(false, || self.exec("INSERT INTO projects
            (project_hash,project_name,project_path,scope_id,domain,created_at,updated_at,metadata)
            SELECT 'migrated-' || substr(s.id,1,16),s.name,NULL,s.id,'coding',?1,?1,'{\"migrated\": true}'
            FROM scopes s WHERE s.source_channel IS NOT 'work-slack'
            AND EXISTS(SELECT 1 FROM entities e WHERE e.scope_id=s.id AND e.source_channel IS NOT 'work-slack')
            AND NOT EXISTS(SELECT 1 FROM projects p WHERE p.scope_id=s.id)", [timestamp()]))
    }

    pub(super) fn insert_scope(
        &self,
        kind: &str,
        name: &str,
        parent: Option<&str>,
        channel: &str,
        metadata: &str,
    ) -> WriteResult<ScopeRow> {
        required("name", name)?;
        required("source_channel", channel)?;
        if !parse(metadata)?.is_object() {
            return Err(invalid("metadata must be a JSON object"));
        }
        match (kind, parent) {
            ("project", None) => (),
            ("project", Some(_)) => {
                return Err(invalid("Project scopes must have parent_id = None"))
            }
            ("topic" | "session", None) => {
                return Err(invalid(format!("{kind} scopes require a parent_id")))
            }
            ("topic" | "session", Some(id)) => {
                let parent = self
                    .one(
                        "SELECT scope_type,source_channel FROM scopes WHERE id=?",
                        [id],
                    )?
                    .ok_or_else(|| invalid(format!("Parent scope '{id}' not found")))?;
                if parent["source_channel"] == "work-slack" && !self.isolated(channel) {
                    return Err(invalid("isolated parent scope"));
                }
                let parent_kind = text(&parent, "scope_type")?;
                if kind == "topic" && parent_kind != "project" {
                    return Err(invalid(format!(
                        "Topic scopes must have a project as parent, got '{parent_kind}'"
                    )));
                }
                if kind == "session" && !matches!(parent_kind, "topic" | "session") {
                    return Err(invalid(format!("Session scopes must have a topic or session as parent, got '{parent_kind}'")));
                }
            }
            _ => {
                return Err(invalid(format!(
                    "Invalid scope_type '{kind}'. Must be one of: ['project', 'topic', 'session']"
                )))
            }
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let stamp = timestamp();
        self.write_one(
            "INSERT INTO scopes(id,parent_id,scope_type,name,metadata,source_channel,created_at)
            VALUES (?,?,?,?,?,?,?)",
            (&id, parent, kind, name, metadata, channel, &stamp),
        )?;
        Ok((
            id,
            kind.into(),
            name.into(),
            stamp,
            parent.map(str::to_owned),
            metadata.into(),
            channel.into(),
        ))
    }

    pub(super) fn scope_rows(
        &self,
        op: &str,
        key: &str,
        kind: Option<&str>,
        public: bool,
    ) -> WriteResult<Vec<ScopeRow>> {
        // UNION (not UNION ALL) also terminates on corrupt legacy cycles.
        let sql = match op {
            "get" => "SELECT * FROM scopes WHERE id=?1",
            "find" => "SELECT * FROM scopes WHERE name=?1 AND (?2 IS NULL OR scope_type=?2) LIMIT 1",
            "children" => "SELECT * FROM scopes WHERE parent_id=?1",
            "siblings" => "SELECT s.* FROM scopes root JOIN scopes s ON s.parent_id IS root.parent_id WHERE root.id=?1 AND s.id!=?1",
            "ancestors" => "WITH RECURSIVE tree AS (SELECT * FROM scopes WHERE id=?1
                UNION SELECT s.* FROM tree t JOIN scopes s ON s.id=t.parent_id WHERE NOT ?2 OR s.source_channel IS NOT 'work-slack')
                SELECT * FROM tree WHERE id!=?1",
            "descendants" => "WITH RECURSIVE tree AS (SELECT * FROM scopes WHERE id=?1
                UNION SELECT s.* FROM tree t JOIN scopes s ON s.parent_id=t.id WHERE NOT ?2 OR s.source_channel IS NOT 'work-slack')
                SELECT * FROM tree WHERE id!=?1",
            _ => return Err(invalid("unknown scope read")),
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = match op {
            "find" => stmt.query((key, kind))?,
            "ancestors" | "descendants" => stmt.query((key, public))?,
            _ => stmt.query([key])?,
        };
        let mut result = Vec::new();
        while let Some(r) = rows.next()? {
            let channel: String = r.get("source_channel")?;
            if public && self.isolated(&channel) {
                continue;
            }
            result.push((
                r.get("id")?,
                r.get("scope_type")?,
                r.get("name")?,
                r.get("created_at")?,
                r.get("parent_id")?,
                r.get::<_, Option<String>>("metadata")?.unwrap_or_default(),
                channel,
            ));
        }
        Ok(result)
    }

    pub(super) fn visible_ids(&self, id: &str) -> WriteResult<Vec<Option<String>>> {
        let mut stmt = self.conn.prepare_cached("WITH RECURSIVE
            root(id) AS (SELECT id FROM scopes WHERE id=?1 AND source_channel IS NOT 'work-slack'),
            below(id) AS (SELECT id FROM root UNION SELECT s.id FROM scopes s JOIN below b ON s.parent_id=b.id
                WHERE s.source_channel IS NOT 'work-slack'),
            above(id) AS (SELECT id FROM root UNION SELECT p.id FROM above a JOIN scopes s ON s.id=a.id
                JOIN scopes p ON p.id=s.parent_id WHERE p.source_channel IS NOT 'work-slack')
            SELECT id FROM below UNION ALL SELECT id FROM above WHERE id!=?1 UNION ALL SELECT NULL FROM root")?;
        let ids = stmt.query_map([id], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn delete_scope(&self, id: &str, cascade: bool) -> WriteResult<bool> {
        self.transaction(false, || {
            let name: Option<String> = self.conn.query_row("SELECT name FROM scopes WHERE id=?", [id], |r| r.get(0)).optional()?;
            let Some(name) = name else { return Ok(false) };
            self.validate_scope(Some(id))?;
            if !cascade {
                let n: i64 = self.conn.query_row("SELECT COUNT(*) FROM scopes WHERE parent_id=?", [id], |r| r.get(0))?;
                if n != 0 { return Err(invalid(format!("Scope '{name}' has {n} children. Use cascade=True to delete with descendants."))); }
            }
            // Never open the lifecycle gate or orphan a registered project, source or managed target.
            const TREE: &str = "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION SELECT s.id FROM scopes s JOIN tree t ON s.parent_id=t.id) ";
            let blocked = self.one(&format!("{TREE} SELECT 1 WHERE
                EXISTS(SELECT 1 FROM projects WHERE scope_id IN tree) OR
                EXISTS(SELECT 1 FROM lifecycle_managed WHERE scope_id IN tree) OR
                EXISTS(SELECT 1 FROM lifecycle_sources WHERE scope_id IN tree) OR
                EXISTS(SELECT 1 FROM scopes WHERE id IN tree AND source_channel='work-slack') OR
                EXISTS(SELECT 1 FROM entities WHERE scope_id IN tree AND source_channel='work-slack') OR
                EXISTS(SELECT 1 FROM relations WHERE scope_id IN tree AND source_channel='work-slack')"), [id])?;
            if blocked.is_some() { return Err(invalid("cannot delete a registered, lifecycle-managed or isolated scope")); }
            // A trigger may silently skip a reassignment or delete via RAISE(IGNORE).
            for table in ["entities", "relations"] {
                self.exec(&format!("{TREE} UPDATE {table} SET scope_id=NULL WHERE scope_id IN tree"), [id])?;
            }
            let expected: usize = self.conn.query_row(&format!("{TREE} SELECT COUNT(*) FROM tree
                WHERE NOT EXISTS(SELECT 1 FROM entities WHERE scope_id IN tree)
                AND NOT EXISTS(SELECT 1 FROM relations WHERE scope_id IN tree)"), [id], |r| r.get(0))?;
            if expected == 0 || self.exec(&format!("{TREE} DELETE FROM scopes WHERE id IN tree"), [id])? != expected {
                return Err(invalid("incomplete scope deletion"));
            }
            Ok(true)
        })
    }
}
