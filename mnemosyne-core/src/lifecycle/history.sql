CREATE TABLE lifecycle_evidence (
    source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
    target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL);

-- Leave room for scattered edits in the active index during a history rebuild.
CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1;
