CREATE TABLE IF NOT EXISTS entities (
        id TEXT PRIMARY KEY,
        type TEXT NOT NULL,
        name TEXT NOT NULL,
        properties TEXT,  -- JSON
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        version INTEGER DEFAULT 1
    , scope_id TEXT DEFAULT NULL, source_channel TEXT NOT NULL DEFAULT 'legacy', content_hash TEXT DEFAULT NULL);

CREATE TABLE IF NOT EXISTS relations (
        id TEXT PRIMARY KEY,
        source_id TEXT NOT NULL,
        target_id TEXT NOT NULL,
        relation_type TEXT NOT NULL,
        properties TEXT,  -- JSON
        created_at TEXT NOT NULL,
        version INTEGER DEFAULT 1, scope_id TEXT DEFAULT NULL, source_channel TEXT NOT NULL DEFAULT 'legacy',
        FOREIGN KEY (source_id) REFERENCES entities(id),
        FOREIGN KEY (target_id) REFERENCES entities(id)
    );

CREATE TABLE IF NOT EXISTS entity_history (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        entity_id TEXT NOT NULL,
        type TEXT NOT NULL,
        name TEXT NOT NULL,
        properties TEXT,
        changed_at TEXT NOT NULL,
        change_type TEXT NOT NULL,  -- created, updated, deleted
        version INTEGER
    );

CREATE INDEX IF NOT EXISTS idx_entities_type ON entities(type);

CREATE INDEX IF NOT EXISTS idx_entities_name ON entities(name);

CREATE INDEX IF NOT EXISTS idx_relations_type ON relations(relation_type);

CREATE INDEX IF NOT EXISTS idx_relations_source ON relations(source_id);

CREATE INDEX IF NOT EXISTS idx_relations_target ON relations(target_id);

CREATE TABLE IF NOT EXISTS scopes (
        id TEXT PRIMARY KEY,
        parent_id TEXT,
        scope_type TEXT NOT NULL CHECK(scope_type IN ('project', 'topic', 'session')),
        name TEXT NOT NULL,
        metadata TEXT DEFAULT '{}',
        source_channel TEXT NOT NULL DEFAULT 'unknown',
        created_at TEXT NOT NULL,
        FOREIGN KEY (parent_id) REFERENCES scopes(id)
    );

CREATE TABLE IF NOT EXISTS projects (
        project_hash TEXT PRIMARY KEY,
        project_name TEXT NOT NULL,
        project_path TEXT,
        scope_id TEXT REFERENCES scopes(id),
        domain TEXT NOT NULL DEFAULT 'coding',
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        metadata TEXT DEFAULT '{}'
    );

CREATE INDEX IF NOT EXISTS idx_projects_path ON projects(project_path);

CREATE INDEX IF NOT EXISTS idx_projects_name ON projects(project_name);

CREATE INDEX IF NOT EXISTS idx_entities_scope ON entities(scope_id);

CREATE INDEX IF NOT EXISTS idx_entities_channel ON entities(source_channel);

CREATE INDEX IF NOT EXISTS idx_relations_scope ON relations(scope_id);

CREATE INDEX IF NOT EXISTS idx_scopes_parent ON scopes(parent_id);

CREATE INDEX IF NOT EXISTS idx_scopes_type ON scopes(scope_type);
