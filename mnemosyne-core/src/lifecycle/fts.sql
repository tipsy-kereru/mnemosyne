-- Line numbers and evidence locators and revisions change on every edit above a
-- declaration and are not useful search terms; excerpts and locations stay indexed.
-- Only the first four evidence entries are trimmed. The view is the external content,
-- so rebuild and integrity-check agree with the triggers.
CREATE VIEW IF NOT EXISTS entity_fts_content(rowid, name, type, properties) AS
    SELECT rowid, name, type,
        CASE WHEN json_valid(properties) THEN json_remove(properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE properties END
    FROM entities;

CREATE VIRTUAL TABLE IF NOT EXISTS entity_fts USING fts5(
        name, type, properties,
        content='entity_fts_content', content_rowid='rowid'
    );

CREATE TRIGGER IF NOT EXISTS entity_ai AFTER INSERT ON entities BEGIN
        INSERT INTO entity_fts(rowid, name, type, properties)
        VALUES (new.rowid, new.name, new.type,
        CASE WHEN json_valid(new.properties) THEN json_remove(new.properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE new.properties END);
    END;

CREATE TRIGGER IF NOT EXISTS entity_ad AFTER DELETE ON entities BEGIN
        INSERT INTO entity_fts(entity_fts, rowid, name, type, properties)
        VALUES ('delete', old.rowid, old.name, old.type,
        CASE WHEN json_valid(old.properties) THEN json_remove(old.properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE old.properties END);
    END;

-- Skip the index when only those positions changed.
CREATE TRIGGER IF NOT EXISTS entity_au AFTER UPDATE ON entities
    WHEN old.rowid IS NOT new.rowid OR old.name IS NOT new.name OR old.type IS NOT new.type
        OR (CASE WHEN json_valid(old.properties) THEN json_remove(old.properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE old.properties END)
        IS NOT (CASE WHEN json_valid(new.properties) THEN json_remove(new.properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE new.properties END)
    BEGIN
        INSERT INTO entity_fts(entity_fts, rowid, name, type, properties)
        VALUES ('delete', old.rowid, old.name, old.type,
        CASE WHEN json_valid(old.properties) THEN json_remove(old.properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE old.properties END);
        INSERT INTO entity_fts(rowid, name, type, properties)
        VALUES (new.rowid, new.name, new.type,
        CASE WHEN json_valid(new.properties) THEN json_remove(new.properties,
            '$.line_start','$.line_end','$.evidence[0].locator','$.evidence[0].revision','$.evidence[1].locator','$.evidence[1].revision','$.evidence[2].locator','$.evidence[2].revision','$.evidence[3].locator','$.evidence[3].revision') ELSE new.properties END);
    END;
