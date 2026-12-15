use super::*;

pub(super) type Metadata = (String, i64, Option<String>, Option<String>);

pub(super) enum Fields {
    Entity(String, String),
    Relation(String, String, String),
    RelationUpdate,
}

pub(super) struct Record {
    pub id: String,
    pub fields: Fields,
    pub create: bool,
    pub properties: String,
    pub stamp: String,
    pub scope_id: Option<String>,
    pub channel: Option<String>,
    pub content_hash: Option<String>,
    pub skip_unchanged: bool,
}

impl Record {
    /// The caller owns the transaction. Never change relation endpoints on update.
    pub(super) fn write(self, db: &Db<'_>) -> WriteResult<Option<Metadata>> {
        let Self {
            id,
            fields,
            create,
            properties,
            stamp,
            scope_id,
            channel,
            content_hash,
            skip_unchanged,
        } = self;
        let (kind, label, read) = match fields {
            Fields::Entity(..) => ("entity", "Entity",
                "SELECT created_at,version,scope_id,source_channel,content_hash
                 FROM entities WHERE id=? AND source_channel IS NOT 'work-slack'"),
            _ => ("relation", "Relation",
                "SELECT r.created_at,r.version,r.scope_id,r.source_channel
                 FROM relations r JOIN entities s ON s.id=r.source_id JOIN entities t ON t.id=r.target_id
                 WHERE r.id=? AND r.source_channel IS NOT 'work-slack'
                 AND s.source_channel IS NOT 'work-slack' AND t.source_channel IS NOT 'work-slack'"),
        };
        let id = id.as_str();
        let properties = properties.as_str();
        let stamp = stamp.as_str();
        let content_hash = content_hash.as_deref();
        if db
            .one(
                "SELECT 1 FROM lifecycle_managed WHERE kind=? AND target_id=?",
                (kind, id),
            )?
            .is_some()
        {
            return Err(invalid("lifecycle-managed record: use lifecycle API"));
        }
        let (created, version, scope, channel) = if create {
            (stamp.to_owned(), 1, scope_id, channel)
        } else {
            let old = db
                .one(read, (id,))?
                .ok_or_else(|| WriteError::Missing(format!("{label} not found: {id}")))?;
            if skip_unchanged
                && content_hash.is_some()
                && old["content_hash"].as_str() == content_hash
            {
                return Ok(None);
            }
            let version = old["version"]
                .as_i64()
                .and_then(|v| v.checked_add(1))
                .ok_or_else(|| invalid("invalid record version"))?;
            (
                old["created_at"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid creation timestamp"))?
                    .to_owned(),
                version,
                scope_id.or_else(|| old["scope_id"].as_str().map(str::to_owned)),
                channel.or_else(|| old["source_channel"].as_str().map(str::to_owned)),
            )
        };
        let changed = if let Fields::Entity(ty, name) = &fields {
            let count = if create {
                db.exec("INSERT INTO entities (id,type,name,properties,created_at,updated_at,version,scope_id,source_channel)
                    VALUES (?,?,?,?,?,?,?,?,?)", (id, ty, name, properties, stamp, stamp, version, scope.as_deref(), channel.as_deref()))?
            } else {
                db.exec("UPDATE entities SET type=?,name=?,properties=?,updated_at=?,version=?,scope_id=?,
                    source_channel=?,content_hash=COALESCE(?,content_hash) WHERE id=?",
                    (ty, name, properties, stamp, version, scope.as_deref(), channel.as_deref(), content_hash, id))?
            };
            if count != 1 {
                return Err(invalid("entity write was not applied"));
            }
            db.exec("INSERT INTO entity_history (entity_id,type,name,properties,changed_at,change_type,version)
                VALUES (?,?,?,?,?,?,?)", (id, ty, name, properties, stamp, if create { "created" } else { "updated" }, version))?
        } else if let Fields::Relation(source, target, ty) = &fields {
            db.exec("INSERT INTO relations (id,source_id,target_id,relation_type,properties,created_at,version,scope_id,source_channel)
                VALUES (?,?,?,?,?,?,?,?,?)", (id, source, target, ty, properties, stamp, version, scope.as_deref(), channel.as_deref()))?
        } else {
            db.exec("UPDATE relations SET properties=?,version=?,scope_id=?,source_channel=? WHERE id=?",
                (properties, version, scope.as_deref(), channel.as_deref(), id))?
        };
        if changed != 1 {
            return Err(invalid("graph write was not applied"));
        }
        Ok(Some((created, version, scope, channel)))
    }
}
