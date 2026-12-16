-- Length first keeps decimal project revisions in append order (9, 10, 11, ...).
-- The check makes the composite key exactly as unique as the original job ID.
CREATE TABLE lifecycle_jobs (
    job_id TEXT NOT NULL, request_digest TEXT NOT NULL, result TEXT NOT NULL,
    completed_at TEXT NOT NULL, id_size INTEGER NOT NULL CHECK(id_size=length(job_id)),
    PRIMARY KEY(id_size,job_id)) WITHOUT ROWID;

CREATE TABLE lifecycle_evidence (
    source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
    target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL);

-- Keep target order for streaming projection. The source tail only locates
-- candidates: both key-changing operations enforce the entire logical key.
CREATE INDEX lifecycle_evidence_key ON lifecycle_evidence(substr(source_id,-12),revision,kind,target_id);
CREATE TRIGGER lifecycle_key_insert BEFORE INSERT ON lifecycle_evidence
WHEN EXISTS(SELECT 1 FROM lifecycle_evidence
    WHERE substr(source_id,-12)=substr(NEW.source_id,-12)
    AND revision=NEW.revision AND kind=NEW.kind AND target_id=NEW.target_id
    AND source_id=NEW.source_id)
BEGIN SELECT RAISE(ABORT,'duplicate lifecycle evidence'); END;
CREATE TRIGGER lifecycle_key_update BEFORE UPDATE OF source_id,revision,kind,target_id ON lifecycle_evidence
WHEN EXISTS(SELECT 1 FROM lifecycle_evidence
    WHERE substr(source_id,-12)=substr(NEW.source_id,-12)
    AND revision=NEW.revision AND kind=NEW.kind AND target_id=NEW.target_id
    AND source_id=NEW.source_id AND rowid!=OLD.rowid)
BEGIN SELECT RAISE(ABORT,'duplicate lifecycle evidence'); END;

CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1;
