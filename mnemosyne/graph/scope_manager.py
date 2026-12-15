"""
Scope Manager for Hierarchical Session Memory

Manages project-topic-session hierarchy with SQLite recursive CTEs
for efficient tree traversal.
"""

import json
import logging
import sqlite3
import uuid
from contextlib import contextmanager
from threading import RLock
from mnemosyne.timestamps import utc_now_iso
from typing import Dict, List, Any, Optional

from mnemosyne.graph.knowledge_graph import Scope

logger = logging.getLogger(__name__)

# Valid scope types and their parent constraints
_SCOPE_TYPE_PARENT_RULES = {
    'project': lambda parent_id: parent_id is None,
    'topic': lambda parent_id: parent_id is not None,
    'session': lambda parent_id: parent_id is not None,
}


class ScopeManager:
    """
    Manages hierarchical scope entities for session-scoped memory.

    Hierarchy: project -> topic -> session (infinite depth supported
    for sessions nesting under sessions).
    """

    def __init__(self, conn: sqlite3.Connection, *, registry=None, writer_lock=None):
        # @MX:ANCHOR: [AUTO] ScopeManager is the central scope CRUD handler
        # @MX:REASON: Used by KnowledgeGraph, query engine, and CLI for all scope operations
        self.conn = conn
        self._registry = registry
        self._writer_lock = writer_lock or RLock()

    @contextmanager
    def _write(self):
        with self._writer_lock:
            if self._registry:
                # The driver owns BEGIN IMMEDIATE and rollback on the same handle.
                yield
                return
            if self.conn.in_transaction:
                raise ValueError("registry mutation cannot join an existing transaction")
            with self.conn:
                self.conn.execute("BEGIN IMMEDIATE")
                yield

    @staticmethod
    def _native_scope(row):
        return Scope(*row[:5], json.loads(row[5] or '{}'), row[6])

    def _native_scopes(self, op, *args):
        return [self._native_scope(row) for row in self._registry(self.conn, op, args)]

    def create_scope(
        self,
        scope_type: str,
        name: str,
        parent_id: Optional[str] = None,
        source_channel: str = 'unknown',
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Scope:
        """
        Create a new scope in the hierarchy.

        Args:
            scope_type: One of 'project', 'topic', 'session'
            name: Human-readable name for the scope
            parent_id: Parent scope ID (NULL for projects)
            source_channel: Origin channel (discord, teams, slack, code, manual)
            metadata: Optional metadata dict

        Returns:
            Created Scope instance

        Raises:
            ValueError: If scope_type is invalid or parent constraint violated
        """
        with self._write():
            if self._registry:
                rows = self._registry(self.conn, "create", (
                    scope_type, name, source_channel, json.dumps(metadata or {}, allow_nan=False),
                ), parent_id=parent_id)
                return self._native_scope(rows[0])
            return self._insert_scope(scope_type, name, parent_id, source_channel, metadata or {})

    def _insert_scope(self, scope_type, name, parent_id, source_channel, metadata):
        """Insert on the Python fallback's open transaction, including during registration."""
        if not name.strip() or not source_channel.strip():
            raise ValueError("name and source_channel must be nonempty strings")
        if not isinstance(metadata, dict):
            raise ValueError("metadata must be a JSON object")
        if scope_type not in _SCOPE_TYPE_PARENT_RULES:
            raise ValueError(
                f"Invalid scope_type '{scope_type}'. "
                f"Must be one of: {list(_SCOPE_TYPE_PARENT_RULES.keys())}"
            )

        validation_fn = _SCOPE_TYPE_PARENT_RULES[scope_type]
        if not validation_fn(parent_id):
            if scope_type == 'project':
                raise ValueError("Project scopes must have parent_id = None")
            else:
                raise ValueError(
                    f"{scope_type.capitalize()} scopes require a parent_id"
                )

        # Validate parent exists and has an allowed type
        if parent_id is not None:
            parent = self.get_scope(parent_id)
            if parent is None:
                logger.warning("Parent scope '%s' not found", parent_id)
                raise ValueError(f"Parent scope '{parent_id}' not found")
            if parent.source_channel == 'work-slack' and source_channel != 'work-slack':
                raise ValueError("isolated parent scope")
            if scope_type == 'topic' and parent.scope_type != 'project':
                logger.warning("Invalid parent type '%s' for topic scope", parent.scope_type)
                raise ValueError(
                    f"Topic scopes must have a project as parent, "
                    f"got '{parent.scope_type}'"
                )
            if scope_type == 'session' and parent.scope_type not in ('topic', 'session'):
                logger.warning("Invalid parent type '%s' for session scope", parent.scope_type)
                raise ValueError(
                    f"Session scopes must have a topic or session as parent, "
                    f"got '{parent.scope_type}'"
                )

        now = utc_now_iso()
        scope_id = uuid.uuid4().hex

        cursor = self.conn.cursor()
        cursor.execute('''
            INSERT INTO scopes (id, parent_id, scope_type, name, metadata, source_channel, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
        ''', (
            scope_id,
            parent_id,
            scope_type,
            name,
            json.dumps(metadata, allow_nan=False),
            source_channel,
            now,
        ))

        logger.info("Created scope %s (%s) with id=%s", name, scope_type, scope_id)
        return Scope(
            id=scope_id,
            parent_id=parent_id,
            scope_type=scope_type,
            name=name,
            created_at=now,
            metadata=metadata,
            source_channel=source_channel,
        )

    def get_scope(self, scope_id: str) -> Optional[Scope]:
        """Retrieve a scope by its ID."""
        if self._registry:
            rows = self._registry(self.conn, "get", (scope_id,))
            return self._native_scope(rows[0]) if rows else None
        cursor = self.conn.cursor()
        row = cursor.execute(
            'SELECT * FROM scopes WHERE id = ?', (scope_id,)
        ).fetchone()

        if row is None:
            return None

        return self._row_to_scope(row)

    def get_ancestors(self, scope_id: str) -> List[Scope]:
        """
        Get all ancestor scopes from immediate parent up to root.
        Uses recursive CTE for efficient traversal.
        """
        if self._registry:
            return self._native_scopes("ancestors", scope_id)
        cursor = self.conn.cursor()
        rows = cursor.execute('''
            WITH RECURSIVE ancestors(id, parent_id, scope_type, name, metadata, source_channel, created_at) AS (
                SELECT s.id, s.parent_id, s.scope_type, s.name, s.metadata, s.source_channel, s.created_at
                FROM scopes s
                WHERE s.id = (SELECT parent_id FROM scopes WHERE id = ?)
                UNION
                SELECT s.id, s.parent_id, s.scope_type, s.name, s.metadata, s.source_channel, s.created_at
                FROM scopes s
                JOIN ancestors a ON s.id = a.parent_id
            )
            SELECT * FROM ancestors
        ''', (scope_id,)).fetchall()

        ancestors = [self._row_to_scope(row) for row in rows]
        logger.debug("get_ancestors(%s) returned %d ancestors", scope_id, len(ancestors))
        return ancestors

    def get_children(self, scope_id: str) -> List[Scope]:
        """Get direct children of a scope."""
        if self._registry:
            return self._native_scopes("children", scope_id)
        cursor = self.conn.cursor()
        rows = cursor.execute(
            'SELECT * FROM scopes WHERE parent_id = ?', (scope_id,)
        ).fetchall()

        return [self._row_to_scope(row) for row in rows]

    def get_siblings(self, scope_id: str) -> List[Scope]:
        """Get scopes sharing the same parent, excluding self."""
        if self._registry:
            return self._native_scopes("siblings", scope_id)
        scope = self.get_scope(scope_id)
        if scope is None:
            return []

        cursor = self.conn.cursor()
        if scope.parent_id is None:
            # Root-level siblings: other scopes with no parent
            rows = cursor.execute(
                'SELECT * FROM scopes WHERE parent_id IS NULL AND id != ?',
                (scope_id,),
            ).fetchall()
        else:
            rows = cursor.execute(
                'SELECT * FROM scopes WHERE parent_id = ? AND id != ?',
                (scope.parent_id, scope_id),
            ).fetchall()

        siblings = [self._row_to_scope(row) for row in rows]
        logger.debug("get_siblings(%s) returned %d siblings", scope_id, len(siblings))
        return siblings

    def get_descendants(self, scope_id: str) -> List[Scope]:
        """
        Get all descendant scopes (children, grandchildren, etc.).
        Uses recursive CTE for efficient traversal.
        """
        if self._registry:
            return self._native_scopes("descendants", scope_id)
        cursor = self.conn.cursor()
        rows = cursor.execute('''
            WITH RECURSIVE descendants(id, parent_id, scope_type, name, metadata, source_channel, created_at) AS (
                SELECT s.id, s.parent_id, s.scope_type, s.name, s.metadata, s.source_channel, s.created_at
                FROM scopes s
                WHERE s.parent_id = ?
                UNION
                SELECT s.id, s.parent_id, s.scope_type, s.name, s.metadata, s.source_channel, s.created_at
                FROM scopes s
                JOIN descendants d ON s.parent_id = d.id
            )
            SELECT * FROM descendants
        ''', (scope_id,)).fetchall()

        descendants = [self._row_to_scope(row) for row in rows]
        logger.debug("get_descendants(%s) returned %d descendants", scope_id, len(descendants))
        return descendants

    def find_scope_by_name(
        self, name: str, scope_type: Optional[str] = None
    ) -> Optional[Scope]:
        """Find a scope by name, optionally filtered by type."""
        if self._registry:
            args = (name, scope_type) if scope_type else (name,)
            rows = self._registry(self.conn, "find", args)
            return self._native_scope(rows[0]) if rows else None
        cursor = self.conn.cursor()

        if scope_type:
            row = cursor.execute(
                'SELECT * FROM scopes WHERE name = ? AND scope_type = ?',
                (name, scope_type),
            ).fetchone()
        else:
            row = cursor.execute(
                'SELECT * FROM scopes WHERE name = ?', (name,)
            ).fetchone()

        if row is None:
            return None

        return self._row_to_scope(row)

    def delete_scope(self, scope_id: str, cascade: bool = False) -> bool:
        """
        Delete a scope.

        Args:
            scope_id: ID of the scope to delete
            cascade: If True, also delete all descendant scopes and
                     reassign their entities to global scope (scope_id=NULL).
                     If False, refuse to delete if children exist.

        Returns:
            True if deleted, False if scope not found

        Raises:
            ValueError: If children require cascade or a scope is registered, managed or isolated.
        """
        with self._write():
            if self._registry:
                return self._registry(self.conn, "delete", (scope_id,), cascade=cascade)
            scope = self.get_scope(scope_id)
            if scope is None:
                return False
            if not cascade and (children := self.get_children(scope_id)):
                raise ValueError(
                    f"Scope '{scope.name}' has {len(children)} children. "
                    "Use cascade=True to delete with descendants."
                )
            tree = """WITH RECURSIVE tree(id) AS (
                SELECT ?1 UNION SELECT s.id FROM scopes s JOIN tree t ON s.parent_id=t.id
            ) """
            params = (scope_id,)
            if self.conn.execute(tree + """SELECT 1 WHERE
                EXISTS(SELECT 1 FROM projects WHERE scope_id IN tree) OR
                EXISTS(SELECT 1 FROM lifecycle_managed WHERE scope_id IN tree) OR
                EXISTS(SELECT 1 FROM lifecycle_sources WHERE scope_id IN tree) OR
                EXISTS(SELECT 1 FROM scopes WHERE id IN tree AND source_channel='work-slack') OR
                EXISTS(SELECT 1 FROM entities WHERE scope_id IN tree AND source_channel='work-slack') OR
                EXISTS(SELECT 1 FROM relations WHERE scope_id IN tree AND source_channel='work-slack')
            """, params).fetchone():
                raise ValueError("cannot delete a registered, lifecycle-managed or isolated scope")
            self.conn.execute(tree + "UPDATE entities SET scope_id=NULL WHERE scope_id IN tree", params)
            self.conn.execute(tree + "UPDATE relations SET scope_id=NULL WHERE scope_id IN tree", params)
            expected = self.conn.execute(tree + """SELECT COUNT(*) FROM tree
                WHERE NOT EXISTS(SELECT 1 FROM entities WHERE scope_id IN tree)
                AND NOT EXISTS(SELECT 1 FROM relations WHERE scope_id IN tree)""", params).fetchone()[0]
            self.conn.execute(tree + "DELETE FROM scopes WHERE id IN tree", params)
            if not expected or self.conn.execute("SELECT changes()").fetchone()[0] != expected:
                raise ValueError("incomplete scope deletion")
            return True

    def resolve_visible_scope_ids(self, scope_id: str) -> List[Optional[str]]:
        """
        Return scope IDs visible from the given scope.

        The result includes: [self_id, ...descendant_ids, ...ancestor_ids, None]
        where None represents the global scope. Entities in any of these scopes
        are visible from the given scope.

        Visibility model:
        - An entity is visible from its own scope
        - An entity in a descendant scope is visible (you can see "down")
        - An entity in an ancestor scope is visible (it "flows down" to you)
        - Global scope (NULL) entities are always visible

        Args:
            scope_id: The scope to resolve visibility for

        Returns:
            List of scope IDs (including None for global).
        """
        if self._registry:
            return self._registry(self.conn, "visible", (scope_id,))
        rows = self.conn.execute("""
            WITH RECURSIVE
            root(id) AS (SELECT id FROM scopes WHERE id=?1 AND source_channel IS NOT 'work-slack'),
            below(id) AS (SELECT id FROM root UNION SELECT s.id FROM scopes s JOIN below b ON s.parent_id=b.id
                WHERE s.source_channel IS NOT 'work-slack'),
            above(id) AS (SELECT id FROM root UNION SELECT p.id FROM above a JOIN scopes s ON s.id=a.id
                JOIN scopes p ON p.id=s.parent_id WHERE p.source_channel IS NOT 'work-slack')
            SELECT id FROM below UNION ALL SELECT id FROM above WHERE id!=?1 UNION ALL SELECT NULL FROM root
        """, (scope_id,))
        return [row[0] for row in rows]

    def _row_to_scope(self, row: sqlite3.Row) -> Scope:
        """Convert a database row to a Scope dataclass."""
        return Scope(
            id=row['id'],
            parent_id=row['parent_id'],
            scope_type=row['scope_type'],
            name=row['name'],
            created_at=row['created_at'],
            metadata=json.loads(row['metadata'] or '{}'),
            source_channel=row['source_channel'],
        )
