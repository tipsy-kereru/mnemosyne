-- Install lifecycle state and guards once, after graph and search schema preparation.
CREATE TABLE lifecycle_state (id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL, wiki_dirty INTEGER NOT NULL, writing INTEGER NOT NULL);

CREATE TABLE lifecycle_sources (
    source_id TEXT PRIMARY KEY, revision INTEGER NOT NULL, source_version TEXT NOT NULL,
    content_hash TEXT NOT NULL, extractor_version TEXT NOT NULL, ontology_version TEXT NOT NULL,
    location TEXT NOT NULL, kind TEXT NOT NULL, scope_id TEXT, source_channel TEXT NOT NULL,
    applied_revision INTEGER, applied_digest TEXT, state TEXT NOT NULL, checkpoint TEXT,
    note_text TEXT, updated_at TEXT NOT NULL);

CREATE TABLE lifecycle_versions (
    source_id TEXT NOT NULL, revision INTEGER NOT NULL, token TEXT NOT NULL,
    state TEXT NOT NULL, observed_at TEXT NOT NULL, applied_at TEXT, note_text TEXT,
    PRIMARY KEY(source_id, revision)) WITHOUT ROWID;

CREATE TABLE lifecycle_evidence (
    source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
    target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL,
    PRIMARY KEY(source_id,revision,kind,target_id));

-- The digest tail bounds the index entry; probes still compare the full ID.
CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(kind,substr(CAST(target_id AS BLOB),-16)) WHERE active=1;

CREATE TABLE lifecycle_managed (
    kind TEXT NOT NULL, target_id TEXT NOT NULL, scope_id TEXT,
    PRIMARY KEY(kind,target_id)) WITHOUT ROWID;

CREATE TABLE lifecycle_legacy (
    kind TEXT NOT NULL, target_id TEXT NOT NULL, payload TEXT NOT NULL,
    PRIMARY KEY(kind,target_id));

CREATE TABLE lifecycle_approvals (
    approval_id TEXT PRIMARY KEY, actor TEXT NOT NULL, generation INTEGER NOT NULL,
    change_json TEXT NOT NULL, created_at TEXT NOT NULL, consumed INTEGER NOT NULL DEFAULT 0);

CREATE TABLE lifecycle_changes (
    record_id TEXT PRIMARY KEY, approval_id TEXT NOT NULL, actor TEXT NOT NULL,
    action TEXT NOT NULL, target_kind TEXT NOT NULL, target_id TEXT NOT NULL,
    scope_id TEXT, change_json TEXT NOT NULL, active INTEGER NOT NULL,
    generation INTEGER NOT NULL, created_at TEXT NOT NULL);

CREATE TABLE lifecycle_jobs (
    job_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, result TEXT NOT NULL,
    completed_at TEXT NOT NULL) WITHOUT ROWID;

CREATE TABLE lifecycle_reviews (
    record_id TEXT NOT NULL, source_id TEXT NOT NULL, revision INTEGER NOT NULL,
    detail TEXT NOT NULL, PRIMARY KEY(record_id,source_id,revision));

CREATE TRIGGER lifecycle_guard_entities_insert
    BEFORE INSERT ON entities
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind='entity' AND target_id IN (NEW.id))
    BEGIN SELECT RAISE(ABORT, 'lifecycle-managed record: use lifecycle API'); END;

CREATE TRIGGER lifecycle_dirty_entities_insert
    AFTER INSERT ON entities
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND ((SELECT generation FROM lifecycle_state WHERE id=1)>0 OR EXISTS(SELECT 1 FROM lifecycle_approvals))
    BEGIN UPDATE lifecycle_state SET generation=generation+1,wiki_dirty=1 WHERE id=1; END;

CREATE TRIGGER lifecycle_guard_entities_update
    BEFORE UPDATE ON entities
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind='entity' AND target_id IN (OLD.id, NEW.id))
    BEGIN SELECT RAISE(ABORT, 'lifecycle-managed record: use lifecycle API'); END;

CREATE TRIGGER lifecycle_dirty_entities_update
    AFTER UPDATE ON entities
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND ((SELECT generation FROM lifecycle_state WHERE id=1)>0 OR EXISTS(SELECT 1 FROM lifecycle_approvals))
    BEGIN UPDATE lifecycle_state SET generation=generation+1,wiki_dirty=1 WHERE id=1; END;

CREATE TRIGGER lifecycle_guard_entities_delete
    BEFORE DELETE ON entities
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind='entity' AND target_id IN (OLD.id))
    BEGIN SELECT RAISE(ABORT, 'lifecycle-managed record: use lifecycle API'); END;

CREATE TRIGGER lifecycle_dirty_entities_delete
    AFTER DELETE ON entities
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND ((SELECT generation FROM lifecycle_state WHERE id=1)>0 OR EXISTS(SELECT 1 FROM lifecycle_approvals))
    BEGIN UPDATE lifecycle_state SET generation=generation+1,wiki_dirty=1 WHERE id=1; END;

CREATE TRIGGER lifecycle_guard_relations_insert
    BEFORE INSERT ON relations
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind='relation' AND target_id IN (NEW.id))
    BEGIN SELECT RAISE(ABORT, 'lifecycle-managed record: use lifecycle API'); END;

CREATE TRIGGER lifecycle_dirty_relations_insert
    AFTER INSERT ON relations
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND ((SELECT generation FROM lifecycle_state WHERE id=1)>0 OR EXISTS(SELECT 1 FROM lifecycle_approvals))
    BEGIN UPDATE lifecycle_state SET generation=generation+1,wiki_dirty=1 WHERE id=1; END;

CREATE TRIGGER lifecycle_guard_relations_update
    BEFORE UPDATE ON relations
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind='relation' AND target_id IN (OLD.id, NEW.id))
    BEGIN SELECT RAISE(ABORT, 'lifecycle-managed record: use lifecycle API'); END;

CREATE TRIGGER lifecycle_dirty_relations_update
    AFTER UPDATE ON relations
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND ((SELECT generation FROM lifecycle_state WHERE id=1)>0 OR EXISTS(SELECT 1 FROM lifecycle_approvals))
    BEGIN UPDATE lifecycle_state SET generation=generation+1,wiki_dirty=1 WHERE id=1; END;

CREATE TRIGGER lifecycle_guard_relations_delete
    BEFORE DELETE ON relations
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND EXISTS(SELECT 1 FROM lifecycle_managed WHERE kind='relation' AND target_id IN (OLD.id))
    BEGIN SELECT RAISE(ABORT, 'lifecycle-managed record: use lifecycle API'); END;

CREATE TRIGGER lifecycle_dirty_relations_delete
    AFTER DELETE ON relations
    WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
    AND ((SELECT generation FROM lifecycle_state WHERE id=1)>0 OR EXISTS(SELECT 1 FROM lifecycle_approvals))
    BEGIN UPDATE lifecycle_state SET generation=generation+1,wiki_dirty=1 WHERE id=1; END;

INSERT INTO lifecycle_state VALUES (1,0,0,0);
