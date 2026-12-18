-- Line numbers, code line locators (L<start>-L<end>) and evidence revisions change on
-- every edit above a declaration and are not useful search terms. Excerpts, locations
-- and other locators such as note paths stay indexed. Only the first four evidence
-- entries are trimmed. The view is the external content, so rebuild and
-- integrity-check agree with the triggers.
CREATE VIEW IF NOT EXISTS entity_fts_content(rowid, name, type, properties) AS
    SELECT rowid, name, type,
        CASE WHEN json_valid(properties) THEN json_remove(properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE properties END
    FROM entities;

CREATE VIRTUAL TABLE IF NOT EXISTS entity_fts USING fts5(
        name, type, properties,
        content='entity_fts_content', content_rowid='rowid'
    );

CREATE TRIGGER IF NOT EXISTS entity_ai AFTER INSERT ON entities BEGIN
        INSERT INTO entity_fts(rowid, name, type, properties)
        VALUES (new.rowid, new.name, new.type,
        CASE WHEN json_valid(new.properties) THEN json_remove(new.properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(new.properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE new.properties END);
    END;

CREATE TRIGGER IF NOT EXISTS entity_ad AFTER DELETE ON entities BEGIN
        INSERT INTO entity_fts(entity_fts, rowid, name, type, properties)
        VALUES ('delete', old.rowid, old.name, old.type,
        CASE WHEN json_valid(old.properties) THEN json_remove(old.properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(old.properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE old.properties END);
    END;

-- Skip the index when only those positions changed.
CREATE TRIGGER IF NOT EXISTS entity_au AFTER UPDATE ON entities
    WHEN old.rowid IS NOT new.rowid OR old.name IS NOT new.name OR old.type IS NOT new.type
        OR (CASE WHEN json_valid(old.properties) THEN json_remove(old.properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(old.properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE old.properties END)
        IS NOT (CASE WHEN json_valid(new.properties) THEN json_remove(new.properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(new.properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE new.properties END)
    BEGIN
        INSERT INTO entity_fts(entity_fts, rowid, name, type, properties)
        VALUES ('delete', old.rowid, old.name, old.type,
        CASE WHEN json_valid(old.properties) THEN json_remove(old.properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(old.properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(old.properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE old.properties END);
        INSERT INTO entity_fts(rowid, name, type, properties)
        VALUES (new.rowid, new.name, new.type,
        CASE WHEN json_valid(new.properties) THEN json_remove(new.properties,
            '$.line_start','$.line_end','$.evidence[0].revision','$.evidence[1].revision','$.evidence[2].revision','$.evidence[3].revision',
            CASE WHEN json_extract(new.properties,'$.evidence[0].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[0].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[1].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[1].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[2].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[2].locator' ELSE '$.line_start' END,
            CASE WHEN json_extract(new.properties,'$.evidence[3].locator') GLOB 'L[0-9]*-L[0-9]*' THEN '$.evidence[3].locator' ELSE '$.line_start' END) ELSE new.properties END);
    END;
