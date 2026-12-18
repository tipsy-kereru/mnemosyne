-- Length first keeps decimal project revisions in append order (9, 10, 11, ...).
-- The check makes the composite key exactly as unique as the original job ID.
-- Key columns come first: SQLite 3.40 reports NULLs that are not there when a
-- WITHOUT ROWID table declares a NOT NULL value column before a key column.
CREATE TABLE lifecycle_jobs (
    id_size INTEGER NOT NULL CHECK(id_size=length(job_id)), job_id TEXT NOT NULL,
    request_digest TEXT NOT NULL, result TEXT NOT NULL, completed_at TEXT NOT NULL,
    PRIMARY KEY(id_size,job_id)) WITHOUT ROWID;
