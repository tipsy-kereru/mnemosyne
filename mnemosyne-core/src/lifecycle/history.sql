-- Length first keeps decimal project revisions in append order (9, 10, 11, ...).
-- The check makes the composite key exactly as unique as the original job ID.
CREATE TABLE lifecycle_jobs (
    job_id TEXT NOT NULL, request_digest TEXT NOT NULL, result TEXT NOT NULL,
    completed_at TEXT NOT NULL, id_size INTEGER NOT NULL CHECK(id_size=length(job_id)),
    PRIMARY KEY(id_size,job_id)) WITHOUT ROWID;

CREATE TABLE lifecycle_evidence (
    source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
    target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL);

-- Leave room for scattered edits in the active index during a history rebuild.
CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1;
