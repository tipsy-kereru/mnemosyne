-- Derived state only. The first projection also covers databases written by
-- older versions. Triggers keep the work set valid across processes and wheels.
CREATE TABLE lifecycle_projection_dirty (
    kind TEXT NOT NULL, target_id TEXT NOT NULL, PRIMARY KEY(kind,target_id)
) WITHOUT ROWID;
CREATE TABLE lifecycle_projection_review (
    kind TEXT NOT NULL, target_id TEXT NOT NULL, source_id TEXT NOT NULL,
    PRIMARY KEY(kind,target_id,source_id)
) WITHOUT ROWID;
CREATE INDEX lifecycle_review_source ON lifecycle_projection_review(source_id);
UPDATE lifecycle_sources SET state='applied' WHERE state='review';
CREATE INDEX lifecycle_project_pair ON relations(source_id,target_id);
CREATE INDEX lifecycle_active_changes ON lifecycle_changes(target_kind,target_id) WHERE active=1;
-- Local source IDs end in a digest. Store a short lookup key per active
-- claim; every source probe also checks the exact ID, including on collisions.
CREATE INDEX lifecycle_active_source ON lifecycle_evidence(substr(source_id,-12)) WHERE active=1;

-- A hidden endpoint removes the row from relations. Keep a reverse lookup
-- until the relation is re-evaluated, including unattributed legacy edges.
CREATE TABLE lifecycle_projection_blocked (
    relation_id TEXT NOT NULL, endpoint TEXT NOT NULL, PRIMARY KEY(relation_id,endpoint)
) WITHOUT ROWID;
CREATE INDEX lifecycle_blocked_endpoint ON lifecycle_projection_blocked(endpoint);

CREATE TRIGGER lifecycle_project_revision AFTER UPDATE OF applied_revision ON lifecycle_sources
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty
    SELECT kind,target_id FROM lifecycle_evidence
    WHERE source_id=NEW.source_id AND revision IN (OLD.applied_revision,NEW.applied_revision);
END;
CREATE TRIGGER lifecycle_project_move AFTER UPDATE OF location ON lifecycle_sources
WHEN OLD.location IS NOT NEW.location
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES ('source',NEW.source_id);
END;
CREATE TRIGGER lifecycle_project_change AFTER INSERT ON lifecycle_changes
WHEN NEW.action!='revise-note'
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES (NEW.target_kind,NEW.target_id);
END;

-- Legacy writers can change endpoint visibility without replacing a source.
CREATE TRIGGER lifecycle_project_legacy AFTER INSERT ON lifecycle_legacy WHEN NEW.kind='relation'
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES ('relation',NEW.target_id);
END;
CREATE TRIGGER lifecycle_project_node_add AFTER INSERT ON entities
WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty
    SELECT 'relation',relation_id FROM lifecycle_projection_blocked WHERE endpoint=NEW.id;
END;
CREATE TRIGGER lifecycle_project_node_remove AFTER DELETE ON entities
WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES ('entity',OLD.id);
END;
CREATE TRIGGER lifecycle_project_node_move AFTER UPDATE OF id ON entities WHEN OLD.id!=NEW.id
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES ('entity',OLD.id),('entity',NEW.id);
END;
CREATE TRIGGER lifecycle_project_edge_add AFTER INSERT ON relations
WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES ('relation',NEW.id);
END;
CREATE TRIGGER lifecycle_project_edge_move AFTER UPDATE OF source_id,target_id ON relations
WHEN (SELECT writing FROM lifecycle_state WHERE id=1)=0
BEGIN
    INSERT OR IGNORE INTO lifecycle_projection_dirty VALUES ('relation',NEW.id);
END;

-- The bootstrap reads all evidence. Only embedding invalidation needs these keys.
INSERT INTO lifecycle_projection_dirty SELECT kind,target_id FROM lifecycle_managed
WHERE kind='entity' AND EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='embeddings');
