CREATE TABLE IF NOT EXISTS document_trees(
    tree_id TEXT PRIMARY KEY, source_hash TEXT NOT NULL, root_node_id TEXT,
    created_at TEXT NOT NULL, superseded_by TEXT, status TEXT NOT NULL DEFAULT 'active'
);
CREATE TABLE IF NOT EXISTS tree_nodes(
    node_id TEXT PRIMARY KEY, tree_id TEXT NOT NULL REFERENCES document_trees(tree_id),
    parent_id TEXT, path TEXT NOT NULL, depth INTEGER NOT NULL, token_start INTEGER NOT NULL,
    token_end INTEGER NOT NULL, summary TEXT, entity_refs TEXT, ordinal INTEGER NOT NULL DEFAULT 0,
    raw_excerpt TEXT
);
CREATE INDEX IF NOT EXISTS idx_document_trees_source ON document_trees(source_hash,status);
CREATE INDEX IF NOT EXISTS idx_tree_nodes_tree ON tree_nodes(tree_id,parent_id);
CREATE VIRTUAL TABLE IF NOT EXISTS tree_node_fts USING fts5(node_id UNINDEXED,tree_id UNINDEXED,summary);
