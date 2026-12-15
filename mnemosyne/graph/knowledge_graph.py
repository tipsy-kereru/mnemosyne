"""
Knowledge Graph Database
SQLite storage with an on-demand NetworkX compatibility graph.
"""

from __future__ import annotations

import json
import logging
import sqlite3
from pathlib import Path
from mnemosyne.timestamps import utc_now_iso
from typing import TYPE_CHECKING, Dict, List, Any, Optional, Tuple
from dataclasses import dataclass, field

if TYPE_CHECKING:
    import networkx as nx

from mnemosyne._topology import connected_components, shortest_path
from mnemosyne.graph import lifecycle
from mnemosyne.graph.hash_sync import compute_content_hash, should_skip

logger = logging.getLogger(__name__)

# Source channels that are isolated from every graph read path.
#
# See docs/SLACK_INTEGRATION_CONTRACT.ko.md §6. The direct Slack
# integration stores its content in the slack_* tables and never writes
# entities or relations (INV-1), so in practice nothing here matches.
# The predicate exists so the default answer is "denied": if a promotion
# path is ever built, it has to open this door deliberately rather than
# inherit visibility. Note this is `work-slack`, not `slack` — the latter
# is the channel for Onyx-sourced documents and stays visible.
ISOLATED_SOURCE_CHANNELS = frozenset({'work-slack'})

_ISOLATION_PARAMS: Tuple[str, ...] = tuple(sorted(ISOLATED_SOURCE_CHANNELS))


def _isolation_clause(table_alias: str = '') -> str:
    """SQL fragment excluding isolated channels; pair with _ISOLATION_PARAMS.

    Rows with a NULL source_channel are kept: `NOT IN` would evaluate to
    NULL and silently drop them.
    """
    prefix = f'{table_alias}.' if table_alias else ''
    placeholders = ','.join('?' * len(_ISOLATION_PARAMS))
    return (
        f'({prefix}source_channel IS NULL OR '
        f'{prefix}source_channel NOT IN ({placeholders}))'
    )


def _is_isolated_channel(source_channel: Optional[str]) -> bool:
    return source_channel in ISOLATED_SOURCE_CHANNELS


# Query-language modifiers that select a scope by name.
SCOPE_MODIFIERS: Tuple[str, ...] = ('session', 'project', 'topic')
_QUERY_MODIFIERS = frozenset({*SCOPE_MODIFIERS, 'channel', 'after', 'before'})


def parse_query_modifiers(query_str: str) -> Tuple[str, Dict[str, str]]:
    """Split a query into its base and its @ modifiers.

    Modifier keys are case-insensitive and returned lowercased; values keep
    their case. Returns (base_query, modifiers) where modifiers holds any of
    session, project, topic, channel, after, before and siblings.
    """
    modifiers: Dict[str, str] = {}
    parts = query_str.split('@')
    base_query = parts[0].strip()

    for part in parts[1:]:
        part = part.strip()
        if ':' in part:
            key, value = part.split(':', 1)
            key = key.lower()
            if key in _QUERY_MODIFIERS:
                modifiers[key] = value
        elif part.lower() == 'siblings':
            modifiers['siblings'] = 'true'

    return base_query, modifiers


@dataclass
class Scope:
    """Hierarchical scope entity for session memory"""
    id: str
    scope_type: str  # 'project', 'topic', or 'session'
    name: str
    created_at: str
    parent_id: Optional[str] = None
    metadata: Dict[str, Any] = field(default_factory=dict)
    source_channel: str = 'unknown'


@dataclass
class Entity:
    """Knowledge graph entity"""
    id: str
    type: str
    name: str
    properties: Dict[str, Any]
    created_at: str
    updated_at: str
    version: int = 1
    scope_id: Optional[str] = None
    source_channel: str = 'legacy'


@dataclass
class Relation:
    """Knowledge graph relation"""
    id: str
    source_id: str
    target_id: str
    relation_type: str
    properties: Dict[str, Any]
    created_at: str
    version: int = 1
    scope_id: Optional[str] = None
    source_channel: str = 'legacy'


class KnowledgeGraph:
    """
    Temporal knowledge graph with SQLite persistence and optional NetworkX export
    """

    def __init__(self, db_path: Optional[str] = None, synchronous: str = "NORMAL"):
        if db_path is None:
            _new_path = Path.home() / "mnemosyne" / "graph" / "knowledge.db"
            _legacy_path = Path.home() / "agent-memory" / "mnemosyne" / "graph" / "knowledge.db"
            if not _new_path.exists() and _legacy_path.exists():
                resolved = _legacy_path
            else:
                resolved = _new_path
        else:
            resolved = Path(db_path)

        self.db_path = resolved
        self.db_path.parent.mkdir(parents=True, exist_ok=True)

        self._synchronous = synchronous.upper()
        self.conn = sqlite3.connect(str(self.db_path), timeout=30.0, check_same_thread=False)
        if getattr(lifecycle._native, "SQLITE_DRIVER_FORMAT", None) == 1:
            try:
                self._statement_cache = lifecycle._native.install_sqlite_driver(self.conn)
            except BaseException:
                self.conn.close()
                raise
        self._read_graph = (
            lifecycle._native.read_graph
            if getattr(lifecycle._native, "GRAPH_READ_FORMAT", None) == 2 else None
        )
        self.conn.row_factory = sqlite3.Row
        self.conn.execute(f"PRAGMA synchronous={self._synchronous}")

        # Connection pool for concurrent read access (Tier 2 hardening).
        # Read connections are query_only=1, separate from this write conn.
        from mnemosyne.graph.connection_pool import ConnectionPool
        self._pool = ConnectionPool(self.db_path, synchronous=self._synchronous)

        self._writer_lock = lifecycle.writer_lock(self.db_path)
        with self._writer_lock:
            try:
                migrate = getattr(lifecycle._native, "GRAPH_MIGRATION_FORMAT", None) == 1 and self.conn.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='entities' "
                    "AND NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name='lifecycle_state')"
                ).fetchone()
                if migrate:
                    try:
                        self.lifecycle_backup_path = lifecycle._native.migrate_graph(self.conn)
                    except ValueError as exc:
                        raise lifecycle.LifecycleError(str(exc)) from exc
                self.conn.execute("PRAGMA journal_mode=WAL")
                if migrate:
                    self._init_application_schema()
                else:
                    self.lifecycle_backup_path = lifecycle.prepare_lifecycle_backup(self.conn, self.db_path)
                    self._init_db()
                    lifecycle.init_lifecycle_schema(self.conn, self.db_path)
            except BaseException:
                self.close()
                raise
        self._nx_graph: Optional[nx.DiGraph] = None
        self._nx_changes = None
        self._nx_data_version = None

        # Wire ScopeManager after DB is initialized
        from mnemosyne.graph.scope_manager import ScopeManager
        self._registry = (
            lifecycle._native.graph_registry
            if getattr(lifecycle._native, "GRAPH_REGISTRY_FORMAT", None) == 1 else None
        )
        self.scope_manager = ScopeManager(self.conn, registry=self._registry, writer_lock=self._writer_lock)

    def _init_db(self):
        """Initialize database schema with session support"""
        cursor = self.conn.cursor()

        # Entities table
        cursor.execute('''
            CREATE TABLE IF NOT EXISTS entities (
                id TEXT PRIMARY KEY,
                type TEXT NOT NULL,
                name TEXT NOT NULL,
                properties TEXT,  -- JSON
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                version INTEGER DEFAULT 1
            )
        ''')

        # Relations table
        cursor.execute('''
            CREATE TABLE IF NOT EXISTS relations (
                id TEXT PRIMARY KEY,
                source_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                relation_type TEXT NOT NULL,
                properties TEXT,  -- JSON
                created_at TEXT NOT NULL,
                version INTEGER DEFAULT 1,
                FOREIGN KEY (source_id) REFERENCES entities(id),
                FOREIGN KEY (target_id) REFERENCES entities(id)
            )
        ''')

        # Entity history for temporal tracking
        cursor.execute('''
            CREATE TABLE IF NOT EXISTS entity_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                entity_id TEXT NOT NULL,
                type TEXT NOT NULL,
                name TEXT NOT NULL,
                properties TEXT,
                changed_at TEXT NOT NULL,
                change_type TEXT NOT NULL,  -- created, updated, deleted
                version INTEGER
            )
        ''')

        # Create indexes
        cursor.execute('CREATE INDEX IF NOT EXISTS idx_entities_type ON entities(type)')
        cursor.execute('CREATE INDEX IF NOT EXISTS idx_entities_name ON entities(name)')
        cursor.execute('CREATE INDEX IF NOT EXISTS idx_relations_type ON relations(relation_type)')
        # The projection's pair index also covers outgoing edges.
        if not cursor.execute(
            "SELECT 1 FROM sqlite_master WHERE type='index' AND name='lifecycle_project_pair' "
            "AND tbl_name='relations'"
        ).fetchone():
            cursor.execute('CREATE INDEX IF NOT EXISTS idx_relations_source ON relations(source_id)')
        cursor.execute('CREATE INDEX IF NOT EXISTS idx_relations_target ON relations(target_id)')

        self.conn.commit()

        # Session schema migration (idempotent)
        self._init_session_schema()

    def _init_session_schema(self):
        """Add session-related tables and columns (idempotent migration)"""
        cursor = self.conn.cursor()

        # Scopes table for hierarchical session memory
        cursor.execute('''
            CREATE TABLE IF NOT EXISTS scopes (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                scope_type TEXT NOT NULL CHECK(scope_type IN ('project', 'topic', 'session')),
                name TEXT NOT NULL,
                metadata TEXT DEFAULT '{}',
                source_channel TEXT NOT NULL DEFAULT 'unknown',
                created_at TEXT NOT NULL,
                FOREIGN KEY (parent_id) REFERENCES scopes(id)
            )
        ''')

        # Detect and add missing columns on entities table
        entity_columns = self._get_table_columns('entities')
        if 'scope_id' not in entity_columns:
            cursor.execute(
                "ALTER TABLE entities ADD COLUMN scope_id TEXT DEFAULT NULL"
            )
        if 'source_channel' not in entity_columns:
            cursor.execute(
                "ALTER TABLE entities ADD COLUMN source_channel TEXT NOT NULL DEFAULT 'legacy'"
            )
        # SPEC-HEADROOM-001 REQ-006: nullable content_hash for skip-unchanged path.
        # Additive + idempotent; existing rows default to NULL (no data rewrite).
        if 'content_hash' not in entity_columns:
            cursor.execute(
                "ALTER TABLE entities ADD COLUMN content_hash TEXT DEFAULT NULL"
            )

        # Detect and add missing columns on relations table
        relation_columns = self._get_table_columns('relations')
        if 'scope_id' not in relation_columns:
            cursor.execute(
                "ALTER TABLE relations ADD COLUMN scope_id TEXT DEFAULT NULL"
            )
        if 'source_channel' not in relation_columns:
            cursor.execute(
                "ALTER TABLE relations ADD COLUMN source_channel TEXT NOT NULL DEFAULT 'legacy'"
            )

        # Projects table for project-scoped knowledge graph
        cursor.execute('''
            CREATE TABLE IF NOT EXISTS projects (
                project_hash TEXT PRIMARY KEY,
                project_name TEXT NOT NULL,
                project_path TEXT,
                scope_id TEXT REFERENCES scopes(id),
                domain TEXT NOT NULL DEFAULT 'coding',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                metadata TEXT DEFAULT '{}'
            )
        ''')
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_projects_path ON projects(project_path)'
        )
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_projects_name ON projects(project_name)'
        )

        # Create session-related indexes
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_entities_scope ON entities(scope_id)'
        )
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_entities_channel ON entities(source_channel)'
        )
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_relations_scope ON relations(scope_id)'
        )
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_scopes_parent ON scopes(parent_id)'
        )
        cursor.execute(
            'CREATE INDEX IF NOT EXISTS idx_scopes_type ON scopes(scope_type)'
        )

        self.conn.commit()

        # SPEC-HEADROOM-001 REQ-001/002/00ROOM: FTS5 external-content virtual
        # table + sync triggers + first-time backfill. Additive, idempotent,
        # degrades gracefully when FTS5 is unavailable.
        from mnemosyne.graph.fts import create_entity_fts
        create_entity_fts(self.conn)
        self._init_application_schema()

    def _init_application_schema(self):
        # SPEC-LONGDOC-001 REQ-LD-003: page-index style long-doc tree tables.
        # Additive, idempotent (guarded by sqlite_master existence checks),
        # no ALTER, no backfill. See mnemosyne/graph/longdoc_schema.py.
        from mnemosyne.graph.longdoc_schema import init_longdoc_schema
        init_longdoc_schema(self.conn)

        # SPEC-NLQUERY-001 REQ-NL-006: append-only chat session tables.
        # Additive, idempotent (sqlite_master-guarded). No DELETE/UPDATE on
        # chat_turns anywhere; archive = status flip on chat_sessions.
        from mnemosyne.query.chat_store import init_chat_schema
        init_chat_schema(self.conn)

        # Slack integration tables (docs/SLACK_INTEGRATION_CONTRACT.ko.md
        # §8.4). Additive, idempotent, sqlite_master-guarded, and isolated
        # from entities/relations. Imports nothing beyond stdlib.
        from mnemosyne.integrations.slack.schema import init_slack_schema
        init_slack_schema(self.conn)

    def _get_table_columns(self, table_name: str) -> List[str]:
        """Get list of column names for a table"""
        cursor = self.conn.cursor()
        result = cursor.execute(f"PRAGMA table_info({table_name})").fetchall()
        return [row['name'] for row in result]

    @property
    def nx_graph(self) -> nx.DiGraph:
        """Unfiltered compatibility view. Use query() for visibility-scoped reads."""
        with self._writer_lock:
            if self.conn.in_transaction:
                # Never publish a caller's uncommitted rows into the shared cache.
                return self._build_networkx()
            if (
                self._nx_graph is None
                or self._nx_changes != self.conn.total_changes
                or self._nx_data_version != self.conn.execute("PRAGMA data_version").fetchone()[0]
            ):
                self._refresh_projection(None)
            return self._nx_graph

    def _build_networkx(self) -> nx.DiGraph:
        """Build the optional compatibility view from the database."""
        try:
            import networkx as nx
        except ModuleNotFoundError as exc:
            if exc.name != "networkx":
                raise
            raise ModuleNotFoundError(
                'kg.nx_graph requires NetworkX. Install with pip install "mnemosyne-kg[networkx]".',
                name="networkx",
            ) from exc

        G = nx.DiGraph()

        cursor = self.conn.cursor()

        for row in cursor.execute('SELECT id, type, name, properties, scope_id, source_channel FROM entities'):
            self._set_node(G, row)
        for row in cursor.execute('SELECT source_id, target_id, relation_type, properties, scope_id, source_channel FROM relations ORDER BY rowid'):
            self._set_edge(G, row)
        return G

    @staticmethod
    def _set_node(graph, row):
        graph.add_node(
            row["id"], type=row["type"], name=row["name"],
            properties=json.loads(row["properties"] or "{}"),
            scope_id=row["scope_id"], source_channel=row["source_channel"],
        )

    @staticmethod
    def _set_edge(graph, row):
        graph.add_edge(
            row["source_id"], row["target_id"], relation_type=row["relation_type"],
            properties=json.loads(row["properties"] or "{}"),
            scope_id=row["scope_id"], source_channel=row["source_channel"],
        )

    def _refresh_projection(self, projection_format):
        """Apply the committed delta only to its matching in-memory snapshot."""
        self.conn.execute("BEGIN")
        try:
            version = self.conn.execute("PRAGMA data_version").fetchone()[0]
            if (
                projection_format not in (1, 2, 3)
                or self._nx_data_version != version
                or (projection_format in (2, 3) and self.conn.execute(
                    "SELECT 1 FROM temp.lifecycle_projection_delta WHERE kind='full'"
                ).fetchone())
            ):
                self._nx_graph = self._build_networkx()
            else:
                graph = self._nx_graph
                for row in self.conn.execute("""
                    SELECT d.first,e.id,e.type,e.name,e.properties,e.scope_id,e.source_channel
                    FROM temp.lifecycle_projection_delta d LEFT JOIN entities e ON e.id=d.first
                    WHERE d.kind='node'"""):
                    if row["id"] is not None:
                        self._set_node(graph, row)
                    elif row["first"] in graph:
                        graph.remove_node(row["first"])
                # DiGraph keeps only the last row for each directed pair. If
                # one parallel relation disappears, expose its predecessor.
                for row in self.conn.execute("""
                    SELECT d.first,d.second,r.source_id,r.target_id,r.relation_type,r.properties,
                           r.scope_id,r.source_channel
                    FROM temp.lifecycle_projection_delta d LEFT JOIN relations r ON r.rowid=(
                        SELECT rowid FROM relations WHERE source_id=d.first AND target_id=d.second
                        AND substr(CAST(target_id AS BLOB),-12)=substr(CAST(d.second AS BLOB),-12)
                        ORDER BY rowid DESC LIMIT 1)
                    WHERE d.kind='edge'"""):
                    if row["source_id"] is not None:
                        self._set_edge(graph, row)
                    elif graph.has_edge(row["first"], row["second"]):
                        graph.remove_edge(row["first"], row["second"])
            self._nx_data_version = version
            self._nx_changes = self.conn.total_changes
        finally:
            self.conn.rollback()

    def add_entity(self, entity: Entity, scope_id: Optional[str] = None,
                   source_channel: str = 'legacy') -> Entity:
        return self._save_record(entity, True, scope_id, source_channel)

    def add_relation(self, relation: Relation, scope_id: Optional[str] = None,
                     source_channel: str = 'legacy') -> Relation:
        return self._save_record(relation, True, scope_id, source_channel)

    def update_entity(
        self,
        entity: Entity,
        source_channel: Optional[str] = None,
        skip_if_unchanged: bool = False,
        source_content: Optional[str] = None,
    ) -> Entity:
        """Append history unless the caller opts into skipping an identical content hash."""
        content_hash = compute_content_hash(source_content) if source_content is not None else None
        return self._save_record(
            entity, False, entity.scope_id, source_channel or entity.source_channel,
            content_hash, skip_if_unchanged,
        )

    def update_relation(
        self, relation: Relation, source_channel: Optional[str] = None
    ) -> Relation:
        """Update relation metadata without changing endpoints/type."""
        return self._save_record(
            relation, False, relation.scope_id, source_channel or relation.source_channel,
        )

    def _save_record(self, record, create, scope, channel, content_hash=None, skip=False):
        kind = "entity" if isinstance(record, Entity) else "relation"
        properties = json.dumps(record.properties)
        with self._writer_lock:
            current = self._nx_graph is not None and self._nx_changes == self.conn.total_changes
            stamp = utc_now_iso()
            if lifecycle._native is not None:
                try:
                    metadata = lifecycle._native.write_graph_record(
                        self.conn, kind, create, record, properties, stamp, scope, channel,
                        content_hash, skip,
                    )
                except ValueError as exc:
                    raise lifecycle.LifecycleError(str(exc)) from exc
            else:
                metadata = self._save_python(
                    kind, create, record, properties, stamp, scope, channel, content_hash, skip,
                )
            if metadata is None:
                return self.get_entity(record.id)

            # Publish caller-visible changes only after the DB and history commit.
            record.created_at, record.version, record.scope_id, record.source_channel = metadata
            if kind == "entity":
                record.updated_at = stamp
            if current:
                attrs = dict(properties=record.properties, scope_id=record.scope_id,
                             source_channel=record.source_channel)
                if kind == "entity":
                    self._nx_graph.add_node(record.id, type=record.type, name=record.name, **attrs)
                else:
                    self._nx_graph.add_edge(
                        record.source_id, record.target_id, relation_type=record.relation_type, **attrs,
                    )
                self._nx_changes = self.conn.total_changes
            return record

    def _save_python(self, kind, create, record, properties, stamp, scope, channel, content_hash, skip):
        """Compatibility writer for installations without a v1 lifecycle core."""
        if self.conn.in_transaction:
            raise lifecycle.LifecycleError("lifecycle mutation cannot join an existing transaction")
        with self.conn:
            self.conn.execute("BEGIN IMMEDIATE")
            store = lifecycle.LifecycleStore(self)
            store.assert_unmanaged(kind, record.id)
            created, version = stamp, 1
            if not create:
                getter = self.get_entity if kind == "entity" else self.get_relation
                old = getter(record.id)
                if old is None:
                    raise KeyError(f"{kind.title()} not found: {record.id}")
                if skip and content_hash is not None:
                    stored = self.conn.execute(
                        "SELECT content_hash FROM entities WHERE id=?", (record.id,)
                    ).fetchone()
                    if should_skip(stored["content_hash"], content_hash):
                        return None
                created, version = old.created_at, old.version + 1
                if scope is None:
                    scope = old.scope_id
                channel = channel or old.source_channel

            if kind == "entity":
                if create:
                    self.conn.execute(
                        """INSERT INTO entities
                           (id,type,name,properties,created_at,updated_at,version,scope_id,source_channel)
                           VALUES (?,?,?,?,?,?,?,?,?)""",
                        (record.id, record.type, record.name, properties, stamp, stamp, version, scope, channel),
                    )
                else:
                    self.conn.execute(
                        """UPDATE entities SET type=?,name=?,properties=?,updated_at=?,version=?,
                           scope_id=?,source_channel=?,content_hash=COALESCE(?,content_hash) WHERE id=?""",
                        (record.type, record.name, properties, stamp, version, scope, channel, content_hash, record.id),
                    )
                self.conn.execute(
                    """INSERT INTO entity_history
                       (entity_id,type,name,properties,changed_at,change_type,version)
                       VALUES (?,?,?,?,?,?,?)""",
                    (record.id, record.type, record.name, properties, stamp,
                     "created" if create else "updated", version),
                )
            elif create:
                self.conn.execute(
                    """INSERT INTO relations
                       (id,source_id,target_id,relation_type,properties,created_at,version,scope_id,source_channel)
                       VALUES (?,?,?,?,?,?,?,?,?)""",
                    (record.id, record.source_id, record.target_id, record.relation_type,
                     properties, stamp, version, scope, channel),
                )
            else:
                self.conn.execute(
                    "UPDATE relations SET properties=?,version=?,scope_id=?,source_channel=? WHERE id=?",
                    (properties, version, scope, channel, record.id),
                )
            return created, version, scope, channel

    def get_relation(self, relation_id: str) -> Optional[Relation]:
        """Get relation by ID, including only visible endpoints."""
        rows = self._relation_rows("relation_id", (relation_id,), {})
        if not rows:
            return None
        key, src, dst, kind, props, created, version, scope, channel = rows[0]
        return Relation(key, src, dst, kind, json.loads(props or '{}'), created, version, scope, channel)

    def get_entity(self, entity_id: str) -> Optional[Entity]:
        """Get entity by ID."""
        rows = self._entity_rows("entity_id", (entity_id,), {})
        return self._entity(rows[0]) if rows else None

    @staticmethod
    def _entity(row):
        key, kind, name, props, created, updated, version, scope, channel = row
        return Entity(key, kind, name, json.loads(props or '{}'), created, updated, version, scope, channel)

    def get_entities_by_type(self, entity_type: str) -> List[Entity]:
        """Get all entities of a specific type."""
        return [self._entity(row) for row in self._entity_rows("entity", (entity_type,), {})]

    def query(self, query_str: str, *, scope_id: Optional[str] = None) -> Dict[str, Any]:
        """
        Query the knowledge graph using a simple query language.

        ``scope_id`` anchors the query on one scope by its exact id, with that
        scope's normal visibility (itself, ancestors, descendants and global),
        intersected with any scope modifiers. It is how callers that already
        resolved a scope (the CLI's auto-detected project) avoid a name lookup;
        the query language itself has no id modifier.

        Query format:
          - entity:type[name] - Find entity by type and name (* is a wildcard)
          - relation:type(source, target) - Find relation by type
          - path:source,target - Find shortest path between entities (name or id)
          - search:term - Search by name or properties

        Modifiers (appended with @):
          - @session:name - Filter to specific session scope
          - @project:name - Filter to specific project scope
          - @topic:name - Filter to specific topic scope
          - @channel:source - Filter by source_channel
          - @after:ISO_DATE - Filter entities created after date
          - @before:ISO_DATE - Filter entities created before date
          - @siblings - Include entities from sibling scopes

        Example: entity:task[status:active]@project:snake-game@channel:code
        """
        query_str = query_str.strip()
        logger.info("Executing query: %s", query_str)

        # Extract @ modifiers from the query
        base_query, modifiers = parse_query_modifiers(query_str)
        if scope_id is not None:
            modifiers['scope_id'] = scope_id  # never produced by the parser

        # Asking for an isolated channel by name is refused explicitly, so
        # the caller learns where the content actually lives. Queries that
        # do not name it are filtered silently instead (contract R25).
        if _is_isolated_channel(modifiers.get('channel')):
            logger.info(
                "Refused query for isolated channel %s", modifiers['channel']
            )
            return {
                'error': 'slack_isolated',
                'hint': 'use `mnemosyne-slack query` for work-slack content',
                'results': [],
                'count': 0,
            }

        # Scope hierarchy query
        if base_query.startswith('scope:'):
            return self._query_scope_hierarchy(base_query, modifiers)

        # Entity query: entity:type[name]
        if base_query.startswith('entity:'):
            return self._query_entity(base_query, modifiers)

        # Relation query: relation:type
        elif base_query.startswith('relation:'):
            return self._query_relation(base_query, modifiers)

        # Path query: path:source,target
        elif base_query.startswith('path:'):
            return self._query_path(base_query, modifiers)

        # Search query: search:term
        elif base_query.startswith('search:'):
            return self._query_search(base_query, modifiers)

        return {'error': 'Unknown query format'}

    def _resolve_scope_filter(
        self, modifiers: Dict[str, str]
    ) -> Optional[List[Optional[str]]]:
        """
        Resolve scope modifiers into a list of visible scope IDs.

        Returns None if no scope filtering is needed (return all).
        Returns a list of scope IDs (including None for global) to filter by.

        Every scope given narrows the result: the visible sets of @session,
        @project, @topic and the ``scope_id`` anchor are intersected, so
        combining scopes from different projects leaves only global entities.
        Modifiers resolve by name, the anchor by exact id. An unknown scope
        matches nothing. @siblings widens each set with its siblings' visible
        scopes before the intersection.
        """
        scope_filter = None
        for kind in (*SCOPE_MODIFIERS, 'scope_id'):
            if kind not in modifiers:
                continue
            if kind == 'scope_id':
                scope = self.scope_manager.get_scope(modifiers[kind])
            else:
                scope = self.scope_manager.find_scope_by_name(modifiers[kind], scope_type=kind)
            if scope is None or _is_isolated_channel(scope.source_channel):
                return []
            visible = self.scope_manager.resolve_visible_scope_ids(scope.id)
            if 'siblings' in modifiers:
                seen = set(visible)
                for sibling in self.scope_manager.get_siblings(scope.id):
                    if not _is_isolated_channel(sibling.source_channel):
                        for key in self.scope_manager.resolve_visible_scope_ids(sibling.id):
                            if key not in seen:
                                visible.append(key)
                                seen.add(key)
            if scope_filter is None:
                scope_filter = visible
            else:
                allowed = set(visible)
                scope_filter = [key for key in scope_filter if key in allowed]
        return scope_filter

    def _build_where_clauses(
        self,
        modifiers: Dict[str, str],
        table_alias: str = 'e',
    ) -> Tuple[List[str], List[Any]]:
        """
        Build WHERE clause fragments and params from modifiers.

        Returns (clauses, params).
        """
        clauses: List[str] = []
        params: List[Any] = []

        # Isolated channels are excluded from every query built here,
        # unconditionally. There is no modifier that opens this.
        clauses.append(_isolation_clause(table_alias))
        params.extend(_ISOLATION_PARAMS)

        # Scope filtering
        scope_filter = self._resolve_scope_filter(modifiers)
        if scope_filter is not None:
            if len(scope_filter) == 0:
                # No matching scope -- force no results
                clauses.append(f'{table_alias}.scope_id IS NULL AND 1=0')
            else:
                # Build IN clause handling NULL for global scope
                has_null = None in scope_filter
                non_null = [s for s in scope_filter if s is not None]

                if has_null and non_null:
                    placeholders = ','.join('?' * len(non_null))
                    clauses.append(
                        f'({table_alias}.scope_id IS NULL OR {table_alias}.scope_id IN ({placeholders}))'
                    )
                    params.extend(non_null)
                elif has_null:
                    clauses.append(f'{table_alias}.scope_id IS NULL')
                else:
                    placeholders = ','.join('?' * len(non_null))
                    clauses.append(
                        f'{table_alias}.scope_id IN ({placeholders})'
                    )
                    params.extend(non_null)

        # Channel filtering
        if 'channel' in modifiers:
            clauses.append(f'{table_alias}.source_channel = ?')
            params.append(modifiers['channel'])

        # Temporal filtering
        if 'after' in modifiers:
            clauses.append(f'{table_alias}.created_at > ?')
            params.append(modifiers['after'])

        if 'before' in modifiers:
            clauses.append(f'{table_alias}.created_at < ?')
            params.append(modifiers['before'])

        return clauses, params

    def _query_scope_hierarchy(
        self, query_str: str, modifiers: Dict[str, str]
    ) -> Dict[str, Any]:
        """Handle scope:name queries returning hierarchy tree with entity counts."""
        name = query_str.replace('scope:', '').strip()

        scope = self.scope_manager.find_scope_by_name(name)
        if scope is None or _is_isolated_channel(scope.source_channel):
            return {'type': 'scope_query', 'error': f'Scope "{name}" not found'}

        if self._read_graph:
            rows = self._read_graph(self.conn, "scope", (scope.id,))
            if not rows:
                return {'type': 'scope_query', 'error': f'Scope "{name}" not found'}
            nodes = {
                key: dict(id=key, name=label, type=kind, entity_count=count, children=[])
                for key, _, label, kind, count in rows
            }
            for key, parent, *_ in rows:
                if key != scope.id:
                    nodes[parent]['children'].append(nodes[key])
            return {'type': 'scope_query', 'scope': nodes[scope.id]}

        # Build hierarchy tree
        def build_tree(s: Scope) -> Dict[str, Any]:
            cursor = self.conn.cursor()
            entity_count = cursor.execute(
                f'SELECT COUNT(*) FROM entities WHERE scope_id = ? '
                f'AND {_isolation_clause()}',
                (s.id, *_ISOLATION_PARAMS),
            ).fetchone()[0]

            children = self.scope_manager.get_children(s.id)
            return {
                'id': s.id,
                'name': s.name,
                'type': s.scope_type,
                'entity_count': entity_count,
                'children': [build_tree(c) for c in children if not _is_isolated_channel(c.source_channel)],
            }

        tree = build_tree(scope)
        return {'type': 'scope_query', 'scope': tree}

    def _read_filters(self, modifiers):
        if not modifiers:
            return ()
        return (self._resolve_scope_filter(modifiers), modifiers.get('channel'),
                modifiers.get('after'), modifiers.get('before'))

    def _entity_rows(self, operation, args, modifiers):
        if self._read_graph:
            return self._read_graph(self.conn, operation, args, *self._read_filters(modifiers))
        clauses, params = self._build_where_clauses(modifiers)
        if operation == "entity_id":
            clauses.append("e.id=?")
        else:
            clauses.append("e.type=?")
            if len(args) == 2:
                clauses.append("e.name LIKE ? ESCAPE '\\'" if operation == "wildcard" else "e.name=?")
        return self.conn.execute(
            "SELECT e.id,e.type,e.name,e.properties,e.created_at,e.updated_at,e.version,"
            "e.scope_id,e.source_channel FROM entities e WHERE " + " AND ".join(clauses),
            (*params, *args),
        ).fetchall()

    def _query_entity(
        self, query_str: str, modifiers: Optional[Dict[str, str]] = None
    ) -> Dict[str, Any]:
        """Handle entity queries with optional scope/channel/temporal filters."""
        parts = query_str.replace('entity:', '').split('[')
        name = parts[1].rstrip(']') if len(parts) > 1 else ''
        operation = "wildcard" if '*' in name else "entity"
        if operation == "wildcard":
            name = name.replace('\\', '\\\\').replace('%', '\\%').replace('_', '\\_').replace('*', '%')
        args = (parts[0], name) if name else (parts[0],)
        rows = self._entity_rows(operation, args, modifiers or {})
        entities = [
            dict(id=key, type=kind, name=label, properties=json.loads(props or '{}'),
                 version=version, scope_id=scope, source_channel=channel)
            for key, kind, label, props, _, _, version, scope, channel in rows
        ]
        logger.info("Entity query returned %d results", len(entities))
        return {'type': 'entity_query', 'results': entities, 'count': len(entities)}

    def _visible_relations(self, modifiers: Dict[str, str]) -> Tuple[str, List[Any]]:
        """An edge must not disclose the ID of a hidden or missing endpoint."""
        clauses, params = self._build_where_clauses(modifiers, 'r')
        scope = {k: v for k, v in modifiers.items() if k in (*SCOPE_MODIFIERS, 'scope_id', 'siblings')}
        for alias in ('s', 't'):
            endpoint, values = self._build_where_clauses(scope, alias)
            clauses.extend(endpoint)
            params.extend(values)
        return (
            'FROM relations r JOIN entities s ON s.id = r.source_id '
            'JOIN entities t ON t.id = r.target_id WHERE ' + ' AND '.join(clauses),
            params,
        )

    def _relation_rows(self, operation, args, modifiers):
        if self._read_graph:
            return self._read_graph(self.conn, operation, args, *self._read_filters(modifiers))
        visible, params = self._visible_relations(modifiers)
        condition = "r.id=?" if operation == "relation_id" else "r.relation_type=?"
        if len(args) == 3:
            condition += " AND r.source_id=? AND r.target_id=?"
            condition += " AND substr(CAST(r.target_id AS BLOB),-12)=substr(CAST(? AS BLOB),-12)"
            args = (*args, args[2])
        return self.conn.execute(
            "SELECT r.id,r.source_id,r.target_id,r.relation_type,r.properties,r.created_at,"
            f"r.version,r.scope_id,r.source_channel {visible} AND {condition} ORDER BY r.rowid",
            (*params, *args),
        ).fetchall()

    def _query_relation(
        self, query_str: str, modifiers: Optional[Dict[str, str]] = None
    ) -> Dict[str, Any]:
        """Handle relation queries with optional scope/channel/temporal filters."""
        parts = query_str.replace('relation:', '').split('(')
        args = [parts[0]]
        if len(parts) > 1:
            endpoints = parts[1].rstrip(')').split(',')
            args.extend((endpoints[0].strip(), endpoints[1].strip()))
        rows = self._relation_rows("relation", args, modifiers or {})
        relations = [
            dict(id=key, source_id=src, target_id=dst, type=kind, properties=json.loads(props or '{}'),
                 version=version, scope_id=scope, source_channel=channel)
            for key, src, dst, kind, props, _, version, scope, channel in rows
        ]
        logger.info("Relation query returned %d results", len(relations))
        return {'type': 'relation_query', 'results': relations, 'count': len(relations)}

    def _visible_topology(self, modifiers: Dict[str, str], *, for_path: bool):
        """Read one snapshot and filter both endpoints before collapsing parallel rows."""
        clauses, params = self._build_where_clauses(modifiers, 'item')
        where = ' AND '.join(clauses)
        field, label, order = ('name', ', relation_type', 'id') if for_path else ('type', '', 'rowid')
        # Start both cursors before exhausting either so they share SQLite's read transaction.
        rows = self.conn.execute(
            f'SELECT id, {field} FROM entities item WHERE {where} ORDER BY item.{order}', params
        )
        edges = self.conn.execute(
            f'SELECT source_id, target_id{label} FROM relations item '
            f'WHERE {where} ORDER BY item.{order}', params
        )
        nodes = dict(rows)
        return nodes, (row for row in edges if row[0] in nodes and row[1] in nodes)

    def _query_path(self, query_str: str, modifiers: Dict[str, str]) -> Dict[str, Any]:
        """Find a path using only visible names, intermediate nodes and edges."""
        args = query_str.removeprefix('path:').strip()
        if args.startswith('(') and args.endswith(')'):
            args = args[1:-1]
        source, _, target = args.partition(',')
        source, target = source.strip(), target.strip()
        if self._read_graph:
            result = self._read_graph(self.conn, "path", (source, target), *self._read_filters(modifiers))
        else:
            result = self._python_path(source, target, modifiers)
        if result is None or not result[0]:
            error = 'Entity not found' if result is None else 'No path found'
            return {'error': error, 'source': source, 'target': target}
        path, labels = result
        edges = [
            {'from': src, 'to': dst, 'relation': label}
            for src, dst, label in zip(path, path[1:], labels)
        ]
        return {'type': 'path', 'path': path, 'edges': edges, 'length': len(edges)}

    def _python_path(self, source, target, modifiers):
        names, edges = self._visible_topology(modifiers, for_path=True)

        def resolve(ref):
            return [ref] if ref in names else [key for key, name in names.items() if name == ref]

        starts, targets = resolve(source), set(resolve(target))
        if not starts or not targets:
            return None
        return shortest_path(starts, targets, edges)

    def _query_search(
        self, query_str: str, modifiers: Optional[Dict[str, str]] = None
    ) -> Dict[str, Any]:
        """Search entities by name or property content with optional filters.

        SPEC-HEADROOM-001 REQ-003/004: prefers the FTS5 ``entity_fts`` index
        with ``bm25()`` ranking so partial/approximate names surface; falls
        back to the original ``LIKE '%term%'`` substring scan (with a warning)
        when FTS5 is unavailable or the table is absent. The response shape
        ``{type:'search', term, results, count}`` is preserved either way.
        """
        if modifiers is None:
            modifiers = {}

        term = query_str.replace('search:', '').strip()
        from mnemosyne.graph import fts as fts_mod

        if self._read_graph:
            filters = self._read_filters(modifiers)
        else:
            clauses, params = self._build_where_clauses(modifiers)
        rows = None
        try:
            if self._read_graph:
                rows = self._read_graph(self.conn, "fts", (fts_mod.build_match_term(term),), *filters)
            elif fts_mod.fts_search_ready(self.conn):
                rows = fts_mod.ranked_search(self.conn, term, clauses, params)
            if rows is None:
                logger.warning(
                    "FTS5 unavailable or entity_fts absent; search:'%s' using LIKE fallback", term
                )
        except sqlite3.OperationalError as exc:
            logger.warning("FTS5 search failed (%s); falling back to LIKE", exc)

        if rows is None:
            patterns = [f'%{t}%' for t in fts_mod.normalize_search_tokens(term)]
            if self._read_graph:
                rows = self._read_graph(self.conn, "like", patterns, *filters)
            else:
                like = ' OR '.join('(e.name LIKE ? OR e.properties LIKE ?)' for _ in patterns)
                where = ' AND '.join([f'({like})', *clauses])
                rows = self.conn.execute(
                    "SELECT e.id,e.type,e.name,e.properties,e.scope_id,e.source_channel "
                    f"FROM entities e WHERE {where}",
                    [p for p in patterns for _ in range(2)] + params,
                )
        entities = [
            dict(id=key, type=kind, name=name, properties=json.loads(props or '{}'),
                 scope_id=scope, source_channel=channel)
            for key, kind, name, props, scope, channel in rows
        ]
        logger.info("Search query '%s' returned %d results", term, len(entities))
        return {'type': 'search', 'term': term, 'results': entities, 'count': len(entities)}

    def get_entity_history(self, entity_id: str) -> List[Dict[str, Any]]:
        """Get temporal history of an entity"""
        if self._read_graph:
            rows = self._read_graph(self.conn, "history", (entity_id,))
        else:
            rows = self.conn.execute(
                "SELECT entity_id,type,name,properties,changed_at,change_type,version "
                "FROM entity_history WHERE entity_id=? ORDER BY version DESC", (entity_id,),
            )
        return [
            dict(entity_id=key, type=kind, name=name, properties=json.loads(props or '{}'),
                 changed_at=stamp, change_type=change, version=version)
            for key, kind, name, props, stamp, change, version in rows
        ]

    def get_stats(self) -> Dict[str, Any]:
        """Get graph statistics including scope distribution"""
        cursor = self.conn.cursor()

        # Isolated channels are left out of every count. No separate
        # "excluded" figure is reported: a count would itself disclose
        # that the content exists.
        if self._read_graph:
            size, relation_count, counts, unique, components = self._read_graph(self.conn, "stats", ())
            type_counts = dict(counts)
        else:
            types, edges = self._visible_topology({}, for_path=False)
            size = len(types)
            type_counts = {}
            for kind in types.values():
                type_counts[kind] = type_counts.get(kind, 0) + 1
            neighbors = {key: [] for key in types}
            pairs = set()
            relation_count = 0
            for source, target in edges:
                relation_count += 1
                pair = (source, target)
                if pair not in pairs:
                    pairs.add(pair)
                    neighbors[source].append(target)
                    neighbors[target].append(source)
            unique = len(pairs)
            components = sum(1 for _ in connected_components(neighbors))
        stats = {
            'entities': size,
            'relations': relation_count,
            'by_type': type_counts,
            'density': unique / (size * (size - 1)) if unique and size > 1 else 0,
            'connected_components': components,
        }

        # Add scope distribution
        try:
            scope_type_counts = {}
            for row in cursor.execute(
                f'SELECT scope_type, COUNT(*) FROM scopes WHERE {_isolation_clause()} GROUP BY scope_type',
                _ISOLATION_PARAMS,
            ):
                scope_type_counts[row['scope_type']] = row[1]

            entity_scope_counts = {}
            for row in cursor.execute(f'''
                SELECT s.name, s.scope_type, COUNT(e.id) as cnt
                FROM scopes s
                LEFT JOIN entities e
                    ON e.scope_id = s.id AND {_isolation_clause('e')}
                WHERE {_isolation_clause('s')}
                GROUP BY s.id
            ''', _ISOLATION_PARAMS * 2):
                entity_scope_counts[row['name']] = {
                    'scope_type': row['scope_type'],
                    'entity_count': row['cnt'],
                }

            stats['scopes'] = {
                'by_type': scope_type_counts,
                'entity_counts_per_scope': entity_scope_counts,
            }
        except sqlite3.OperationalError as e:
            # Scopes table might not exist yet in edge migration cases
            logger.error("Database error reading scope stats: %s", e)
            stats['scopes'] = {'by_type': {}, 'entity_counts_per_scope': {}}

        return stats

    # -- Scope convenience delegates --

    def create_scope(
        self,
        scope_type: str,
        name: str,
        parent_id: Optional[str] = None,
        source_channel: str = 'unknown',
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Scope:
        """Create a new scope. Delegates to ScopeManager."""
        return self.scope_manager.create_scope(
            scope_type=scope_type,
            name=name,
            parent_id=parent_id,
            source_channel=source_channel,
            metadata=metadata,
        )

    def get_scope(self, scope_id: str) -> Optional[Scope]:
        """Get a scope by ID. Delegates to ScopeManager."""
        return self.scope_manager.get_scope(scope_id)

    # -- Tombstone and timeline support --

    def tombstone_entity(self, entity_id: str, reason: str = '') -> bool:
        """Soft-delete an entity by recording a tombstone.

        Adds ``tombstoned_at``, ``valid_to`` (current ISO time) and
        ``tombstone_reason`` to the entity's properties, then persists via
        ``update_entity`` so the version is incremented and a history entry is
        recorded. The entity is NOT physically deleted and remains queryable via
        ``get_entity``. This mirrors the tombstone-only deletion pattern used
        elsewhere in Mnemosyne.

        Returns:
            True if the entity existed and was tombstoned, False otherwise.
        """
        entity = self.get_entity(entity_id)
        if entity is None:
            return False

        now = utc_now_iso()
        entity.properties['tombstoned_at'] = now
        entity.properties['valid_to'] = now
        entity.properties['tombstone_reason'] = reason
        self.update_entity(entity)
        logger.info("Tombstoned entity %s (%s)", entity_id, reason)
        return True

    def is_tombstoned(self, entity_id: str) -> bool:
        """Check whether an entity has been tombstoned."""
        entity = self.get_entity(entity_id)
        if entity is None:
            return False
        return 'tombstoned_at' in entity.properties

    def get_active_entities(self, scope_id: Optional[str] = None,
                            entity_type: Optional[str] = None) -> List[Entity]:
        """Get entities that have not been tombstoned.

        Like ``get_entities_by_type`` but excludes tombstoned entities.
        Optionally filtered by scope and/or entity type.
        """
        if self._read_graph:
            scopes = None if scope_id is None else [scope_id]
            args = () if entity_type is None else (entity_type,)
            rows = self._read_graph(self.conn, "active", args, scopes)
        else:
            sql = (
                "SELECT id,type,name,properties,created_at,updated_at,version,scope_id,source_channel "
                "FROM entities WHERE (properties IS NULL OR properties NOT LIKE '%tombstoned_at%') "
                f"AND {_isolation_clause()}"
            )
            params: List[Any] = list(_ISOLATION_PARAMS)
            if scope_id is not None:
                sql += " AND scope_id = ?"
                params.append(scope_id)
            if entity_type is not None:
                sql += " AND type = ?"
                params.append(entity_type)
            rows = self.conn.execute(sql, params)
        return [self._entity(row) for row in rows]

    def get_entity_timeline(self, entity_id: str) -> Dict[str, Any]:
        """Return the current entity state and its full temporal history.

        Structure::

            {
              "entity_id": ...,
              "current": {...} or None,
              "history": [...],   # ordered by version DESC
              "is_tombstoned": bool,
            }
        """
        entity = self.get_entity(entity_id)
        if entity is not None:
            current: Optional[Dict[str, Any]] = {
                'id': entity.id,
                'type': entity.type,
                'name': entity.name,
                'properties': entity.properties,
                'created_at': entity.created_at,
                'updated_at': entity.updated_at,
                'version': entity.version,
                'scope_id': entity.scope_id,
                'source_channel': entity.source_channel,
            }
            tombstoned = 'tombstoned_at' in entity.properties
        else:
            current = None
            tombstoned = False

        history = self.get_entity_history(entity_id)
        return {
            'entity_id': entity_id,
            'current': current,
            'history': history,
            'is_tombstoned': tombstoned,
        }

    def get_read_conn(self):
        """Return a thread-local read-only connection from the pool.

        The connection has ``query_only=1`` set — any write attempt raises.
        Use this for read-heavy paths (search, get_entity, timeline) to
        avoid blocking on the single write connection.
        """
        return self._pool.get_read_conn()

    def wal_checkpoint(self, mode: str = "TRUNCATE") -> dict:
        """Run a WAL checkpoint. Call after batch writes to bound WAL growth."""
        return self._pool.wal_checkpoint(mode)

    def close(self):
        """Close database connections (write conn + pool)."""
        with self._writer_lock:
            self._pool.close()
            self._statement_cache = None
            self.conn.close()

    # -- Project registry helpers --

    def register_project(
        self,
        project_hash: str,
        project_name: str,
        project_path: str,
        domain: str = "coding",
        metadata: Optional[Dict[str, Any]] = None,
    ) -> str:
        """Register the project and its root in one transaction. First registration wins."""
        with self.scope_manager._write():
            if self._registry:
                return self._registry(self.conn, "register", (
                    project_hash, project_name, str(project_path), domain,
                    json.dumps(metadata or {}, allow_nan=False),
                ))
            if not project_hash.strip():
                raise ValueError("project_hash must be a nonempty string")
            existing = self.get_project_by_hash(project_hash)
            if existing:
                return existing["scope_id"]
            scope = self.scope_manager._insert_scope(
                "project", project_name, None, "auto-detect", metadata or {}
            )
            self.conn.execute(
                """INSERT INTO projects
                   (project_hash, project_name, project_path, scope_id, domain, created_at, updated_at, metadata)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?)""",
                (project_hash, project_name, str(project_path), scope.id, domain,
                 scope.created_at, scope.created_at, json.dumps(scope.metadata)),
            )
            return scope.id

    def get_project_by_hash(self, project_hash: str) -> Optional[Dict[str, Any]]:
        """Get project details by hash."""
        if self._registry:
            return json.loads(self._registry(self.conn, "hash", (project_hash,)))
        row = self.conn.execute(
            "SELECT * FROM projects WHERE project_hash = ?",
            (project_hash,),
        ).fetchone()
        if row is None:
            return None
        return dict(row)

    def get_project_by_name(self, name: str) -> Optional[Dict[str, Any]]:
        """Get project details by name."""
        if self._registry:
            return json.loads(self._registry(self.conn, "name", (name,)))
        row = self.conn.execute(
            "SELECT * FROM projects WHERE project_name = ?",
            (name,),
        ).fetchone()
        if row is None:
            return None
        return dict(row)

    def list_projects(self) -> List[Dict[str, Any]]:
        """List registered projects with direct, non-isolated entity counts."""
        if self._registry:
            return json.loads(self._registry(self.conn, "list", ()))
        cursor = self.conn.cursor()
        rows = cursor.execute(
            """SELECT p.*, COUNT(e.id) AS entity_count
               FROM projects p
               LEFT JOIN entities e ON e.scope_id = p.scope_id AND e.source_channel IS NOT 'work-slack'
               WHERE NOT EXISTS (SELECT 1 FROM scopes s WHERE s.id=p.scope_id AND s.source_channel='work-slack')
               GROUP BY p.project_hash
               ORDER BY p.updated_at DESC"""
        ).fetchall()
        return [dict(r) for r in rows]

    def get_project_scope_id(self, project_path: str) -> Optional[str]:
        """Look up scope_id for a project by its canonical path."""
        if self._registry:
            return self._registry(self.conn, "path", (str(project_path),))
        row = self.conn.execute(
            "SELECT scope_id FROM projects WHERE project_path = ?",
            (project_path,),
        ).fetchone()
        return row["scope_id"] if row else None

    def unregister_project(self, project_hash: str) -> bool:
        """Remove a project registration (does not delete entities)."""
        with self.scope_manager._write():
            if self._registry:
                return self._registry(self.conn, "unregister", (project_hash,))
            return self.conn.execute(
                "DELETE FROM projects WHERE project_hash = ?", (project_hash,)
            ).rowcount == 1

    def migrate_projects(self) -> int:
        """Backfill registrations for unregistered scopes with visible entities."""
        with self.scope_manager._write():
            if self._registry:
                return self._registry(self.conn, "migrate", ())
            return self.conn.execute(
                """INSERT INTO projects
                   (project_hash,project_name,project_path,scope_id,domain,created_at,updated_at,metadata)
                   SELECT 'migrated-' || substr(s.id,1,16),s.name,NULL,s.id,'coding',?1,?1,'{"migrated": true}'
                   FROM scopes s WHERE s.source_channel IS NOT 'work-slack'
                   AND EXISTS(SELECT 1 FROM entities e WHERE e.scope_id=s.id AND e.source_channel IS NOT 'work-slack')
                   AND NOT EXISTS(SELECT 1 FROM projects p WHERE p.scope_id=s.id)""",
                (utc_now_iso(),),
            ).rowcount


def main():
    """Deprecated: use mnemosyne.graph.cli:main instead."""
    from mnemosyne.graph.cli import main as cli_main
    cli_main()


if __name__ == '__main__':
    main()
