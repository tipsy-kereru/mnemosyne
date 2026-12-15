CREATE VIRTUAL TABLE IF NOT EXISTS entity_fts USING fts5(
        name, type, properties,
        content='entities', content_rowid='rowid'
    );

CREATE TRIGGER IF NOT EXISTS entity_ai AFTER INSERT ON entities BEGIN
        INSERT INTO entity_fts(rowid, name, type, properties)
        VALUES (new.rowid, new.name, new.type, new.properties);
    END;

CREATE TRIGGER IF NOT EXISTS entity_ad AFTER DELETE ON entities BEGIN
        INSERT INTO entity_fts(entity_fts, rowid, name, type, properties)
        VALUES ('delete', old.rowid, old.name, old.type, old.properties);
    END;

CREATE TRIGGER IF NOT EXISTS entity_au AFTER UPDATE ON entities BEGIN
        INSERT INTO entity_fts(entity_fts, rowid, name, type, properties)
        VALUES ('delete', old.rowid, old.name, old.type, old.properties);
        INSERT INTO entity_fts(rowid, name, type, properties)
        VALUES (new.rowid, new.name, new.type, new.properties);
    END;
