"""
SPEC-HEADROOM-001 FTS5 ranked search (REQ-001, REQ-002, REQ-00ROOM, REQ-003).

Provides an idempotent schema helper that creates the ``entity_fts`` FTS5
external-content virtual table over ``entities`` plus the three sync triggers
(insert / update / delete), and backfills the FTS index from any pre-existing
``entities`` rows on first creation. Also provides the ranked search helper
used by ``KnowledgeGraph._query_search``.

All schema DDL here is additive and idempotent: each statement is guarded by
an existence check against ``sqlite_master``, matching the existing
``_init_session_schema`` convention in ``knowledge_graph.py``.
"""

import logging
import re
import sqlite3
import unicodedata
from typing import Any, List, Optional

logger = logging.getLogger(__name__)


def normalize_search_tokens(term: str) -> List[str]:
    """Generate normalized search variants for Korean alias matching.

    Expands a search term into variants that match different representations:
    - "내부 처리" -> ["내부 처리", "내부처리", "내부", "처리"]
    - "내부-처리" -> ["내부-처리", "내부처리", "내부", "처리"]

    This handles Korean text that may be written with or without spaces/hyphens.

    Args:
        term: The raw search term from user input.

    Returns:
        List of normalized variants, ordered by specificity (exact > compact > split).
    """
    if not term:
        return []

    # NFKC normalization for Korean compatibility
    normalized = unicodedata.normalize("NFKC", term).strip()

    variants = {
        normalized,  # exact: "내부 처리"
    }

    # Compact: remove spaces, hyphens, slashes, underscores -> "내부처리"
    compact = re.sub(r"[\s\-_/]+", "", normalized)
    if compact:
        variants.add(compact)

    # Split: individual tokens -> ["내부", "처리"]
    split_tokens = [
        token for token in re.split(r"[\s\-_/]+", normalized)
        if token
    ]
    variants.update(split_tokens)

    # Return ordered by specificity (exact > compact > split)
    result = []
    if normalized:
        result.append(normalized)
    if compact and compact != normalized:
        result.append(compact)
    for token in split_tokens:
        if token not in result:
            result.append(token)

    return result


def fts5_compile_available(conn: sqlite3.Connection) -> bool:
    """True iff the stdlib sqlite3 was compiled with FTS5 support."""
    try:
        opts = [r[0] for r in conn.execute("PRAGMA compile_options")]
    except sqlite3.Error:
        return False
    return "ENABLE_FTS5" in opts


def entity_fts_exists(conn: sqlite3.Connection) -> bool:
    """True iff the ``entity_fts`` virtual table currently exists."""
    row = conn.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name='entity_fts'"
    ).fetchone()
    return row is not None


# Keep identical to mnemosyne-core/src/lifecycle/fts.sql.
_SCHEMA = """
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
"""


def _current(conn: sqlite3.Connection) -> bool:
    (count,) = conn.execute(
        "SELECT count(*) FROM sqlite_master WHERE "
        "(type='table' AND name='entity_fts' AND instr(sql,'entity_fts_content')) "
        "OR (type='view' AND name='entity_fts_content') "
        "OR (type='trigger' AND name IN ('entity_ai','entity_ad','entity_au') "
        "AND tbl_name='entities' AND instr(sql,'$.evidence[3].locator'') ELSE'))"
    ).fetchone()
    return count == 5


def create_entity_fts(conn: sqlite3.Connection) -> bool:
    """Create or upgrade the entity_fts index, its content view and sync triggers.

    Idempotent: safe to call on every schema init. An older index (including
    line numbers) or a partial trigger set is replaced and rebuilt once from
    ``entities``. Returns False if the runtime sqlite3 lacks FTS5 support
    (REQ-004 graceful degradation).
    """
    if not fts5_compile_available(conn):
        logger.warning(
            "FTS5 not enabled in this sqlite3 build; entity search will use LIKE fallback"
        )
        return False
    if entity_fts_exists(conn) and _current(conn):
        return True

    # REQ-001/002: external-content FTS5 table (default unicode61 tokenizer) kept in
    # sync by AFTER INSERT/UPDATE/DELETE triggers. The index is derived data, but keep
    # page size and merge settings across the rebuild.
    config = ""
    if conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_fts_config'"
    ).fetchone():
        config = "".join(row[0] for row in conn.execute(
            "SELECT 'INSERT INTO entity_fts(entity_fts, rank) VALUES('"
            " || quote(k) || ',' || quote(v) || ');'"
            " FROM entity_fts_config WHERE k != 'version'"
        ))
    try:
        conn.executescript(
            "BEGIN IMMEDIATE;"
            "DROP TRIGGER IF EXISTS entity_ai; DROP TRIGGER IF EXISTS entity_ad;"
            "DROP TRIGGER IF EXISTS entity_au; DROP TABLE IF EXISTS entity_fts;"
            "DROP VIEW IF EXISTS entity_fts_content;"
            + _SCHEMA
            + config
            + "INSERT INTO entity_fts(entity_fts) VALUES('rebuild'); COMMIT;"
        )
    except sqlite3.Error:
        if conn.in_transaction:
            conn.rollback()
        raise
    logger.info("entity_fts built from %d entities", _count(conn, "entities"))
    return True


def _count(conn: sqlite3.Connection, table: str) -> int:
    return conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]


def fts_search_ready(conn: sqlite3.Connection) -> bool:
    """True iff FTS5 is available AND entity_fts is present and queryable."""
    if not fts5_compile_available(conn):
        return False
    return entity_fts_exists(conn)


def build_match_term(term: str) -> str:
    """Translate a user search term into a safe FTS5 MATCH expression.

    User search terms are treated as plain text, not FTS5 syntax. This prevents
    characters like '-' from being interpreted as FTS5 operators (e.g.,
    "내부-처리" causing "no such column: 처리" errors).

    Strategy: split the term into tokens and match each with prefix search.
    This enables bidirectional matching:
    - "내부처리" -> "내부"* OR "처리"* matches "내부 처리"
    - "내부 처리" -> "내부"* OR "처리"* matches "내부처리"

    Terms that look like explicit FTS5 queries (already quoted, has AND/OR, etc.)
    are passed through unchanged.

    Args:
        term: Raw user search term.

    Returns:
        FTS5 MATCH expression with OR logic for each token.
    """
    if not term:
        return ""

    # Detect explicit FTS5 syntax (user knows what they're doing)
    # Look for quoted phrases, explicit AND/OR, parenthetical groups
    if '"' in term or (' AND ' in term.upper()) or (' OR ' in term.upper()) or term.startswith('('):
        return term

    # Generate normalized variants and get split tokens
    tokens = normalize_search_tokens(term)
    if not tokens:
        return ""

    # Use individual tokens for prefix matching (not phrase search)
    # This enables "내부"* OR "처리"* to match both "내부 처리" and "내부처리"
    # Extract individual tokens from all variants (unique, non-empty)
    seen = set()
    individual_tokens = []
    for token in tokens:
        # Split each variant further by delimiters
        for part in re.split(r"[\s\-_/]+", token):
            if part and part not in seen:
                seen.add(part)
                individual_tokens.append(part)

    if not individual_tokens:
        return ""

    # Quote each token for phrase search and add prefix wildcard
    # Join with OR to match any token
    return " OR ".join(f'"{token}"*' for token in individual_tokens)


def ranked_from(where_clauses: Optional[List[str]]) -> str:
    # Drive the join from FTS in rank order, regardless of the table's rank
    # override. Only fetch entity rows until enough pass the filters.
    where = " WHERE " + " AND ".join(where_clauses) if where_clauses else ""
    return (
        "FROM entity_fts(?, 'bm25()') CROSS JOIN entities e ON e.rowid=entity_fts.rowid"
        f"{where} ORDER BY entity_fts.rank LIMIT ?"
    )


def ranked_search(
    conn: sqlite3.Connection,
    term: str,
    where_clauses: Optional[List[str]] = None,
    where_params: Optional[List[Any]] = None,
    limit: int = 100,
) -> List[sqlite3.Row]:
    """Run a bm25-ranked FTS5 search joined back to the entities table.

    ``where_clauses`` / ``where_params`` are scope/channel/time fragments
    already built against the ``e`` (entities) alias by the caller, so the
    FTS5 path composes transparently with the existing modifier machinery.

    Returns rows ordered by bm25 relevance (best match first).
    """
    sql = (
        "SELECT e.id, e.type, e.name, e.properties, e.scope_id, e.source_channel "
        + ranked_from(where_clauses)
    )
    return conn.execute(sql, (build_match_term(term), *(where_params or ()), limit)).fetchall()
