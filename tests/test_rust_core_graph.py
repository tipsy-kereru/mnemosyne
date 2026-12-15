"""
Integration tests for Rust core graph module.

Tests the PyO3 bindings for graph query operations:
- query_entities
- query_relations
- find_path
- get_stats
"""

import json
import os
import sqlite3
import tempfile
from contextlib import closing

import pytest

import mnemosyne_core
from mnemosyne_core import (
    EntityQuery,
    RelationQuery,
    EntityResult,
    RelationResult,
    PathResult,
)
from mnemosyne.graph.knowledge_graph import Entity, KnowledgeGraph, Relation


@pytest.fixture
def test_db():
    """Create a test database with sample entities and relations."""
    fd, path = tempfile.mkstemp(suffix=".db")
    os.close(fd)

    conn = sqlite3.connect(path)
    conn.row_factory = sqlite3.Row

    # Create schema
    conn.execute(
        """
        CREATE TABLE entities (
            id TEXT PRIMARY KEY,
            type TEXT NOT NULL,
            name TEXT NOT NULL,
            properties TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            version INTEGER DEFAULT 1,
            scope_id TEXT,
            source_channel TEXT DEFAULT 'legacy'
        )
    """
    )

    conn.execute(
        """
        CREATE TABLE relations (
            id TEXT PRIMARY KEY,
            source_id TEXT NOT NULL,
            target_id TEXT NOT NULL,
            relation_type TEXT NOT NULL,
            properties TEXT,
            created_at TEXT NOT NULL,
            version INTEGER DEFAULT 1,
            scope_id TEXT,
            source_channel TEXT DEFAULT 'legacy'
        )
    """
    )

    # Insert test entities
    entities = [
        ("e1", "function", "authenticateUser", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", 1, "s1", "rust"),
        ("e2", "class", "AuthService", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", 1, "s1", "rust"),
        ("e3", "function", "validateToken", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", 1, "s1", "rust"),
        ("e4", "function", "fetchUserData", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", 1, "s2", "python"),
        ("e5", "class", "UserController", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", 1, "s2", "python"),
        ("e6", "function", "logout", "{}", "2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z", 1, None, "legacy"),
    ]

    for e in entities:
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at, version, scope_id, source_channel) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            e,
        )

    # Insert test relations
    relations = [
        ("r1", "e2", "e1", "contains", "{}", "2024-01-01T00:00:00Z", 1, "s1", "rust"),
        ("r2", "e1", "e3", "calls", "{}", "2024-01-01T00:00:00Z", 1, "s1", "rust"),
        ("r3", "e5", "e4", "contains", "{}", "2024-01-01T00:00:00Z", 1, "s2", "python"),
        ("r4", "e2", "e5", "depends_on", "{}", "2024-01-01T00:00:00Z", 1, None, "rust"),
    ]

    for r in relations:
        conn.execute(
            "INSERT INTO relations (id, source_id, target_id, relation_type, properties, created_at, version, scope_id, source_channel) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            r,
        )

    conn.commit()
    conn.close()

    yield path

    # Cleanup
    os.unlink(path)


class TestRustCoreGraph:
    """Test Rust core graph module."""

    def test_query_entities_all(self, test_db):
        """Test query_entities returns all entities when no filters applied."""
        query = EntityQuery(
            search_term=None,
            entity_type=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        assert len(results) == 6
        assert all(isinstance(r, EntityResult) for r in results)

    def test_query_entities_by_type(self, test_db):
        """Test query_entities filters by entity type."""
        query = EntityQuery(
            search_term=None,
            entity_type="function",
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        assert len(results) == 4
        assert all(r.entity_type == "function" for r in results)

    def test_query_entities_by_scope(self, test_db):
        """Test query_entities filters by scope."""
        query = EntityQuery(
            search_term=None,
            entity_type=None,
            scope_id="s1",
            limit=100,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        assert len(results) == 3
        assert all(r.scope_id == "s1" for r in results)

    def test_query_entities_with_search_term(self, test_db):
        """Test query_entities with search term."""
        query = EntityQuery(
            search_term="auth",
            entity_type=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        # Should match "authenticateUser" and "AuthService"
        assert len(results) >= 2
        names = [r.name for r in results]
        assert "authenticateUser" in names or "AuthService" in names

    def test_query_entities_combined_filters(self, test_db):
        """Test query_entities with type and scope filters combined."""
        query = EntityQuery(
            search_term=None,
            entity_type="class",
            scope_id="s1",
            limit=100,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        assert len(results) == 1
        assert results[0].id == "e2"
        assert results[0].name == "AuthService"

    def test_query_entities_limit(self, test_db):
        """Test query_entities respects limit parameter."""
        query = EntityQuery(
            search_term=None,
            entity_type=None,
            scope_id=None,
            limit=2,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        assert len(results) == 2

    def test_query_entities_result_structure(self, test_db):
        """Test EntityResult has correct structure."""
        query = EntityQuery(
            search_term=None,
            entity_type="class",
            scope_id=None,
            limit=1,
        )

        results = mnemosyne_core.query_entities(test_db, query)

        assert len(results) == 1
        r = results[0]

        assert isinstance(r.id, str)
        assert isinstance(r.entity_type, str)
        assert isinstance(r.name, str)
        assert isinstance(r.properties, str)
        assert isinstance(r.created_at, str)
        assert isinstance(r.updated_at, str)
        assert isinstance(r.version, int)
        assert r.scope_id is None or isinstance(r.scope_id, str)
        assert isinstance(r.source_channel, str)

    def test_query_relations_all(self, test_db):
        """Test query_relations returns all relations when no filters applied."""
        query = RelationQuery(
            source=None,
            relation=None,
            target=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 4
        assert all(isinstance(r, RelationResult) for r in results)

    def test_query_relations_by_source(self, test_db):
        """Test query_relations filters by source."""
        query = RelationQuery(
            source="e2",
            relation=None,
            target=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 2
        assert all(r.source_id == "e2" for r in results)

    def test_query_relations_by_type(self, test_db):
        """Test query_relations filters by relation type."""
        query = RelationQuery(
            source=None,
            relation="contains",
            target=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 2
        assert all(r.relation_type == "contains" for r in results)

    def test_query_relations_by_target(self, test_db):
        """Test query_relations filters by target."""
        query = RelationQuery(
            source=None,
            relation=None,
            target="e1",
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 1
        assert results[0].target_id == "e1"

    def test_query_relations_by_scope(self, test_db):
        """Test query_relations filters by scope."""
        query = RelationQuery(
            source=None,
            relation=None,
            target=None,
            scope_id="s1",
            limit=100,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 2
        assert all(r.scope_id == "s1" for r in results)

    def test_query_relations_combined_filters(self, test_db):
        """Test query_relations with source and type filters combined."""
        query = RelationQuery(
            source="e2",
            relation="contains",
            target=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 1
        assert results[0].id == "r1"

    def test_query_relations_limit(self, test_db):
        """Test query_relations respects limit parameter."""
        query = RelationQuery(
            source=None,
            relation=None,
            target=None,
            scope_id=None,
            limit=2,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) == 2

    def test_query_relations_result_structure(self, test_db):
        """Test RelationResult has correct structure."""
        query = RelationQuery(
            source="e2",
            relation=None,
            target=None,
            scope_id=None,
            limit=1,
        )

        results = mnemosyne_core.query_relations(test_db, query)

        assert len(results) >= 1
        r = results[0]

        assert isinstance(r.id, str)
        assert isinstance(r.source_id, str)
        assert isinstance(r.target_id, str)
        assert isinstance(r.relation_type, str)
        assert isinstance(r.properties, str)
        assert isinstance(r.created_at, str)
        assert isinstance(r.version, int)
        assert r.scope_id is None or isinstance(r.scope_id, str)
        assert isinstance(r.source_channel, str)

    def test_find_path_direct(self, test_db):
        """Test find_path finds direct connections."""
        result = mnemosyne_core.find_path(test_db, "AuthService", "authenticateUser")

        assert result is not None
        assert isinstance(result, PathResult)
        assert result.length == 1
        assert len(result.path) == 2
        assert result.path[0] == "e2"
        assert result.path[1] == "e1"
        assert len(result.relations) == 1
        assert result.relations[0] == "contains"

    def test_find_path_multi_hop(self, test_db):
        """Test find_path finds multi-hop paths."""
        result = mnemosyne_core.find_path(test_db, "AuthService", "validateToken")

        assert result is not None
        assert result.length == 2
        assert result.path == ["e2", "e1", "e3"]
        assert result.relations == ["contains", "calls"]

    def test_find_path_no_path(self, test_db):
        """Test find_path returns None when no path exists."""
        # e6 (logout) has no connections
        result = mnemosyne_core.find_path(test_db, "logout", "fetchUserData")

        assert result is None

    def test_find_path_unknown_entity(self, test_db):
        """Test find_path handles unknown entities gracefully."""
        with pytest.raises(ValueError, match="Source entity not found: UnknownEntity"):
            mnemosyne_core.find_path(test_db, "UnknownEntity", "authenticateUser")

    def test_get_stats_basic(self, test_db):
        """Test get_stats returns basic statistics."""
        stats = mnemosyne_core.get_stats(test_db)

        assert stats.entity_count == 6
        assert stats.relation_count == 4
        assert stats.scope_count == 0  # No scopes table in test DB

    def test_get_stats_type_counts(self, test_db):
        """Test get_stats returns type distribution."""
        stats = mnemosyne_core.get_stats(test_db)

        type_counts = json.loads(stats.type_counts)
        assert type_counts.get("function") == 4
        assert type_counts.get("class") == 2


class TestRustCoreGraphEmpty:
    """Test graph module with empty database."""

    @pytest.fixture
    def empty_db(self):
        """Create an empty test database."""
        fd, path = tempfile.mkstemp(suffix=".db")
        os.close(fd)

        conn = sqlite3.connect(path)
        conn.execute(
            """
            CREATE TABLE entities (
                id TEXT PRIMARY KEY,
                type TEXT NOT NULL,
                name TEXT NOT NULL,
                properties TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                version INTEGER DEFAULT 1,
                scope_id TEXT,
                source_channel TEXT DEFAULT 'legacy'
            )
        """
        )
        conn.execute(
            """
            CREATE TABLE relations (
                id TEXT PRIMARY KEY,
                source_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                relation_type TEXT NOT NULL,
                properties TEXT,
                created_at TEXT NOT NULL,
                version INTEGER DEFAULT 1,
                scope_id TEXT,
                source_channel TEXT DEFAULT 'legacy'
            )
        """
        )
        conn.commit()
        conn.close()

        yield path

        os.unlink(path)

    def test_query_entities_empty(self, empty_db):
        """Test query_entities on empty database."""
        query = EntityQuery(
            search_term=None,
            entity_type=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_entities(empty_db, query)

        assert len(results) == 0

    def test_query_relations_empty(self, empty_db):
        """Test query_relations on empty database."""
        query = RelationQuery(
            source=None,
            relation=None,
            target=None,
            scope_id=None,
            limit=100,
        )

        results = mnemosyne_core.query_relations(empty_db, query)

        assert len(results) == 0

    def test_get_stats_empty(self, empty_db):
        """Test get_stats on empty database."""
        stats = mnemosyne_core.get_stats(empty_db)

        assert stats.entity_count == 0
        assert stats.relation_count == 0

        type_counts = json.loads(stats.type_counts)
        assert len(type_counts) == 0


@pytest.fixture
def graph(tmp_path):
    kg = KnowledgeGraph(str(tmp_path / "graph.db"))
    try:
        yield kg
    finally:
        kg.close()


def _function(kg, identity, name=None, scope=None, channel="code"):
    kg.add_entity(
        Entity(identity, "function", name or identity, {"source_file": f"{identity}.py"}, "", ""),
        scope_id=scope, source_channel=channel,
    )


def _edge(kg, identity, src, dst, scope=None, channel="code", kind="calls"):
    kg.add_relation(
        Relation(identity, src, dst, kind, {"line": 7}, ""),
        scope_id=scope, source_channel=channel,
    )


def _check_stats(kg):
    expected = kg.get_stats()
    actual = mnemosyne_core.get_stats(str(kg.db_path))
    assert actual.entity_count == expected["entities"]
    assert actual.relation_count == expected["relations"]
    assert actual.scope_count == sum(expected["scopes"]["by_type"].values())
    assert json.loads(actual.type_counts) == expected["by_type"]


def _check_path(kg, start, end):
    expected = kg.query(f"path:{start},{end}")
    actual = mnemosyne_core.find_path(str(kg.db_path), start, end)
    assert actual.path == expected["path"]
    assert actual.relations == [edge["relation"] for edge in expected["edges"]]
    assert actual.length == expected["length"]
    return actual.path


def test_live_reads_match_python_on_scoped_parallel_graph(graph, monkeypatch):
    alpha = graph.create_scope("project", "alpha").id
    child = graph.create_scope("topic", "notes", parent_id=alpha).id
    beta = graph.create_scope("project", "beta").id
    for key, scope in (("a", alpha), ("b", child), ("c", None), ("d", beta)):
        _function(graph, key, scope=scope)
    _function(graph, "private", scope=alpha, channel="work-slack")
    _edge(graph, "one", "a", "b", alpha)
    _edge(graph, "two", "a", "b", alpha, kind="latest")
    _edge(graph, "other-channel", "a", "b", alpha, channel="notes", kind="note")
    _edge(graph, "hidden", "a", "b", alpha, channel="work-slack", kind="secret")
    _edge(graph, "next", "b", "c", child)
    _edge(graph, "loop", "c", "c")
    _edge(graph, "outside", "a", "d", alpha)
    _edge(graph, "bridge", "a", "private", alpha)
    _edge(graph, "orphan", "b", "missing")
    graph.conn.execute("UPDATE entities SET properties=NULL,version=5000000000 WHERE id='d'")
    graph.conn.commit()

    def snapshot():
        return {
            "queries": [graph.query(q) for q in (
                "entity:function[a*]@project:alpha", "entity:function@project:missing",
                "relation:calls@project:alpha", "relation:calls(a,b)@channel:code",
                "search:py@project:alpha", "scope:alpha", "path:a,c@project:alpha@channel:code",
                "path:a,c@before:1900", "path:a,d@project:alpha", "path:a,a", "path:c,a",
            )],
            "entities": graph.get_entities_by_type("function"),
            "active": graph.get_active_entities(alpha, "function"),
            "relation": graph.get_relation("bridge"),
            "timeline": graph.get_entity_timeline("d"),
            "stats": graph.get_stats(),
        }

    result = snapshot()
    assert result["queries"][6]["edges"][0]["relation"] == "calls"
    assert result["stats"]["relations"] == 6
    assert result["stats"]["density"] == 4 / 12
    assert result["relation"] is None
    assert result["timeline"]["current"]["version"] == 5000000000
    monkeypatch.setattr(graph, "_read_graph", None)
    assert snapshot() == result


def test_path_scope_anchor_and_visible_parallel_edges_match_python(graph, monkeypatch):
    foreign = graph.register_project("foreign", "shared", "/foreign")
    local = graph.register_project("local", "shared", "/local")
    topic = graph.create_scope("topic", "notes", parent_id=local).id
    first = graph.create_scope("session", "first", parent_id=topic).id
    second = graph.create_scope("session", "second", parent_id=topic).id
    private = graph.create_scope("project", "private", source_channel="work-slack").id
    _function(graph, "a", "start", foreign)
    _function(graph, "b", "start", first)
    _function(graph, "c", "finish", second)
    _function(graph, "global")
    _edge(graph, "0", "b", "c", foreign, kind="outside")
    _edge(graph, "1", "b", "c", local, channel="work-slack", kind="private")
    _edge(graph, "4", "b", "c", topic, kind="last-id")
    _edge(graph, "2", "b", "c", topic, kind="first-id")
    _edge(graph, "3", "b", "c", topic, kind="last-row")
    _edge(graph, "bridge", "b", "a", local)

    assert graph._read_graph is not None
    for read in (graph._read_graph, None):
        monkeypatch.setattr(graph, "_read_graph", read)
        assert graph.query("path:start,start", scope_id=local)["path"] == ["b"]
        assert graph.query("path:start,finish@session:first", scope_id=local)["error"] == "Entity not found"
        path = graph.query("path:start,finish@session:first@topic:notes@siblings", scope_id=topic)
        assert path["edges"] == [{"from": "b", "to": "c", "relation": "first-id"}]
        rows = graph.query("entity:function@topic:notes", scope_id=foreign)["results"]
        assert [row["id"] for row in rows] == ["global"]
        assert graph.query("entity:function@siblings", scope_id=private)["results"] == []
        assert graph.query("relation:calls", scope_id=local)["results"] == []


def test_live_read_uses_callers_uncommitted_snapshot_and_authorizer():
    with closing(KnowledgeGraph(":memory:")) as kg:
        _function(kg, "a")
        _function(kg, "b")
        _edge(kg, "edge", "a", "b")
        native = kg._read_graph
        for read in (None, native):
            kg._read_graph = read
            kg.conn.execute("UPDATE entities SET name='pending' WHERE id='b'")
            assert kg.query("path:a,pending")["path"] == ["a", "b"]
            assert kg.get_entity("b").name == "pending"
            assert kg.get_stats()["connected_components"] == 1
            assert kg.conn.in_transaction
            kg.conn.rollback()
            assert kg.query("path:a,pending")["error"] == "Entity not found"

        def deny_dispatch(action, table, function, db, origin):
            if action == sqlite3.SQLITE_FUNCTION and function == "mnemosyne_dispatch":
                return sqlite3.SQLITE_DENY
            return sqlite3.SQLITE_OK

        kg.conn.set_authorizer(deny_dispatch)
        with pytest.raises(sqlite3.DatabaseError, match="not authorized"):
            kg.get_entity("a")
        with pytest.raises(sqlite3.DatabaseError, match="not authorized"):
            kg.query("path:a,b")
        kg.conn.set_authorizer(None)
        assert kg.query("path:a,b")["length"] == 1


def test_live_path_keeps_one_wal_snapshot_across_frontiers(graph):
    for key in ("a", "b", "c"):
        _function(graph, key)
    _edge(graph, "ab", "a", "b")
    _edge(graph, "bc", "b", "c")
    with closing(sqlite3.connect(graph.db_path)) as writer:
        committed = []

        def remove_edge(sql):
            if "FROM relations r JOIN entities e" in sql and not committed:
                with writer:
                    writer.execute("DELETE FROM relations WHERE id='bc'")
                committed.append(True)

        graph.conn.set_trace_callback(remove_edge)
        try:
            assert graph.query("path:a,c")["path"] == ["a", "b", "c"]
        finally:
            graph.conn.set_trace_callback(None)
        assert committed
        assert graph.query("path:a,c")["error"] == "No path found"


def test_minimal_schema_keeps_null_channels_and_empty_properties(test_db):
    with closing(sqlite3.connect(test_db)) as conn:
        conn.execute("UPDATE entities SET source_channel=NULL, properties=NULL WHERE id='e1'")
        conn.execute("UPDATE relations SET source_channel=NULL, properties='' WHERE id='r1'")
        conn.commit()
    rows = mnemosyne_core.query_entities(test_db, EntityQuery(search_term="authenticateUser"))
    edges = mnemosyne_core.query_relations(test_db, RelationQuery(target="e1"))
    assert [(r.id, r.properties) for r in rows] == [("e1", "{}")]
    assert [(r.id, r.properties) for r in edges] == [("r1", "{}")]
    assert mnemosyne_core.find_path(test_db, "AuthService", "authenticateUser").path == ["e2", "e1"]
    stats = mnemosyne_core.get_stats(test_db, scope_id="s1")
    assert (stats.entity_count, stats.relation_count, stats.scope_count) == (3, 2, 0)
    assert json.loads(stats.type_counts) == {"function": 2, "class": 1}
    path = mnemosyne_core.find_path(test_db, "AuthService", "validateToken", scope_id="s1")
    assert path.path == ["e2", "e1", "e3"]


def test_scope_counts_handle_legacy_null_and_isolated_channels(test_db):
    with closing(sqlite3.connect(test_db)) as conn:
        conn.executescript(
            "CREATE TABLE scopes (id TEXT PRIMARY KEY);"
            "INSERT INTO scopes VALUES ('s1'), ('s2');"
        )
        assert mnemosyne_core.get_stats(test_db).scope_count == 2
        assert mnemosyne_core.get_stats(test_db, scope_id="s2").scope_count == 1
        conn.executescript(
            "ALTER TABLE scopes ADD COLUMN source_channel TEXT;"
            "UPDATE scopes SET source_channel='work-slack' WHERE id='s2';"
        )
    assert mnemosyne_core.get_stats(test_db).scope_count == 1
    assert mnemosyne_core.get_stats(test_db, scope_id="s1").scope_count == 1
    stats = mnemosyne_core.get_stats(test_db, scope_id="s2")
    assert (stats.entity_count, stats.relation_count, stats.scope_count) == (2, 1, 0)


def test_same_name_queries_keep_file_identity_scope_and_order(graph):
    db = str(graph.db_path)
    alpha = graph.create_scope("project", "alpha").id
    beta = graph.create_scope("project", "beta").id
    _function(graph, "h", "render", alpha, "work-slack")
    _function(graph, "b", "render", beta)
    _function(graph, "z", "render", alpha)
    _function(graph, "a", "render", alpha, "slack")  # Onyx, not work-slack

    rows = mnemosyne_core.query_entities(db, EntityQuery(entity_type="function", scope_id=alpha))
    assert [
        dict(id=r.id, type=r.entity_type, name=r.name, properties=json.loads(r.properties),
             version=r.version, scope_id=r.scope_id, source_channel=r.source_channel)
        for r in rows
    ] == graph.query("entity:function@project:alpha")["results"]
    assert [r.id for r in rows] == ["z", "a"]

    for term in ("render", "render-preview", "absent"):
        expected = graph.query(f"search:{term}@project:alpha")["results"]
        actual = mnemosyne_core.query_entities(db, EntityQuery(search_term=term, scope_id=alpha))
        assert [r.id for r in actual] == [r["id"] for r in expected]
    limited = mnemosyne_core.query_entities(db, EntityQuery(search_term="render", scope_id=alpha, limit=1))
    assert [r.id for r in limited] == ["z"]
    assert mnemosyne_core.query_entities(db, EntityQuery(scope_id="missing")) == []
    _check_stats(graph)


def test_search_fallback_keeps_channel_filter(graph):
    db = str(graph.db_path)
    _function(graph, "hidden", "(render", channel="work-slack")
    _function(graph, "visible", "(render")
    # An invalid MATCH expression falls back to LIKE; so does a missing index.
    for term in ("(", "(ｒｅｎｄｅｒ", "render-preview"):
        if term == "render-preview":
            graph.conn.executescript(
                "DROP TRIGGER IF EXISTS entity_ai; DROP TRIGGER IF EXISTS entity_ad;"
                "DROP TRIGGER IF EXISTS entity_au; DROP TABLE IF EXISTS entity_fts;"
            )
        expected = graph.query(f"search:{term}")["results"]
        actual = mnemosyne_core.query_entities(db, EntityQuery(search_term=term))
        assert [r.id for r in actual] == [r["id"] for r in expected] == ["visible"]


@pytest.mark.parametrize("ranked", [True, False])
def test_search_normalizes_unicode_before_matching_and_limit(graph, ranked):
    from mnemosyne.graph.fts import fts_search_ready

    db = str(graph.db_path)
    alpha = graph.create_scope("project", "alpha").id
    beta = graph.create_scope("project", "beta").id
    _function(graph, "other", "render 내부처리", beta)
    _function(graph, "secret", "render 내부처리", alpha, "work-slack")
    _function(graph, "local", "render 내부처리", alpha)
    _function(graph, "width", "ｒｅｎｄｅｒ", alpha)
    if ranked:
        if not fts_search_ready(graph.conn):
            pytest.skip("SQLite lacks FTS5")
    else:
        graph.conn.executescript(
            "DROP TRIGGER IF EXISTS entity_ai; DROP TRIGGER IF EXISTS entity_ad;"
            "DROP TRIGGER IF EXISTS entity_au; DROP TABLE IF EXISTS entity_fts;"
        )

    for term in ("ｒｅｎｄｅｒ", "내부－처리", "내부처리"):
        expected = graph.query(f"search:{term}@project:alpha")["results"]
        query = EntityQuery(search_term=term, scope_id=alpha, limit=1)
        assert [r.id for r in mnemosyne_core.query_entities(db, query)] == [r["id"] for r in expected] == ["local"]
    if ranked:
        query = EntityQuery(search_term='"ｒｅｎｄｅｒ"', scope_id=alpha)
        assert [r.id for r in mnemosyne_core.query_entities(db, query)] == ["width"]
    for term in ("", "　"):
        assert mnemosyne_core.query_entities(db, EntityQuery(search_term=term, scope_id=alpha)) == []


def test_scope_filters_both_endpoints_and_edges_before_limit_and_traversal(graph):
    db = str(graph.db_path)
    alpha = graph.create_scope("project", "alpha").id
    beta = graph.create_scope("project", "beta").id
    for scope, prefix in ((beta, "b"), (alpha, "a")):
        _function(graph, f"{prefix}1", "start", scope)
        _function(graph, f"{prefix}2", "end", scope)
    _edge(graph, "other", "b1", "b2", beta)
    _function(graph, "global")
    _function(graph, "foreign", scope=beta)
    _function(graph, "hidden", scope=alpha, channel="work-slack")
    for bridge in ("global", "foreign", "hidden"):
        _edge(graph, f"in-{bridge}", "a1", bridge, alpha)
        _edge(graph, f"out-{bridge}", bridge, "a2", alpha)
    _edge(graph, "wrong-scope", "a1", "a2", beta)
    _edge(graph, "global-edge", "a1", "a2", kind="imports")
    _edge(graph, "isolated", "a1", "a2", alpha, "work-slack", kind="contains")

    assert mnemosyne_core.find_path(db, "start", "end", scope_id=None).path == ["a1", "a2"]
    assert mnemosyne_core.find_path(db, "start", "end", scope_id=alpha) is None
    assert mnemosyne_core.find_path(db, "start", "start", scope_id=alpha).path == ["a1"]
    for name in ("global", "foreign", "hidden"):
        with pytest.raises(ValueError, match=f"Target entity not found: {name}"):
            mnemosyne_core.find_path(db, "start", name, scope_id=alpha)

    _function(graph, "via", scope=alpha)
    _edge(graph, "first", "a1", "via", alpha)
    _edge(graph, "second", "via", "a2", alpha)
    query = RelationQuery(source="a1", relation="calls", scope_id=alpha, limit=1)
    assert [r.id for r in mnemosyne_core.query_relations(db, query)] == ["first"]
    assert [r.id for r in mnemosyne_core.query_relations(db, RelationQuery(scope_id=alpha))] == ["first", "second"]
    assert mnemosyne_core.find_path(db, "start", "end", scope_id=alpha).path == ["a1", "via", "a2"]
    assert mnemosyne_core.find_path(db, "end", "start", scope_id=alpha) is None
    stats = mnemosyne_core.get_stats(db, scope_id=alpha)
    assert (stats.entity_count, stats.relation_count, stats.scope_count) == (3, 2, 1)
    assert json.loads(stats.type_counts) == {"function": 3}
    stats = mnemosyne_core.get_stats(db, scope_id=None)
    assert (stats.entity_count, stats.relation_count, stats.scope_count) == (7, 9, 2)

    for missing in ("", "missing", "' OR 1=1 --"):
        assert mnemosyne_core.query_relations(db, RelationQuery(scope_id=missing)) == []
        with pytest.raises(ValueError, match="Source entity not found: start"):
            mnemosyne_core.find_path(db, "start", "end", scope_id=missing)
        stats = mnemosyne_core.get_stats(db, scope_id=missing)
        assert (stats.entity_count, stats.relation_count, stats.scope_count) == (0, 0, 0)
        assert json.loads(stats.type_counts) == {}


def test_relation_filters_direction_stats_and_isolated_edges(graph):
    db = str(graph.db_path)
    alpha = graph.create_scope("project", "alpha").id
    beta = graph.create_scope("project", "beta").id
    for identity, scope in (("x", alpha), ("y", alpha), ("z", alpha), ("u", beta), ("v", beta)):
        _function(graph, identity, scope=scope)
    _edge(graph, "hidden", "y", "x", alpha, "work-slack")
    _edge(graph, "outside", "u", "v", beta)
    _edge(graph, "second", "x", "z", alpha)
    _edge(graph, "first", "x", "y", alpha)

    rows = mnemosyne_core.query_relations(db, RelationQuery(relation="calls", scope_id=alpha))
    assert [
        dict(id=r.id, source_id=r.source_id, target_id=r.target_id, type=r.relation_type,
             properties=json.loads(r.properties), version=r.version, scope_id=r.scope_id,
             source_channel=r.source_channel)
        for r in rows
    ] == graph.query("relation:calls@project:alpha")["results"]
    assert [r.id for r in rows] == ["second", "first"]
    query = RelationQuery(source="x", relation="calls", scope_id=alpha, limit=1)
    assert [r.id for r in mnemosyne_core.query_relations(db, query)] == ["second"]
    reverse = RelationQuery(source="y", target="x", relation="calls")
    assert mnemosyne_core.query_relations(db, reverse) == graph.query("relation:calls(y,x)")["results"] == []
    # Never traverse isolated edge content, even between two ordinary nodes.
    assert mnemosyne_core.find_path(db, "y", "x") is None
    _check_stats(graph)


@pytest.mark.parametrize("first_incoming", ["left", "right"])
def test_path_visible_endpoints_direction_and_ties(graph, first_incoming):
    db = str(graph.db_path)
    _function(graph, "secret", "start", channel="work-slack")
    _function(graph, "z", "start")
    _function(graph, "a", "start")
    _function(graph, "bridge", channel="work-slack")
    for identity in ("left", "right", "end"):
        _function(graph, identity)
    _edge(graph, "in", "z", "bridge")
    _edge(graph, "out", "bridge", "end")
    assert graph.query("path:start,end")["error"] == "No path found"
    assert mnemosyne_core.find_path(db, "start", "end") is None
    assert mnemosyne_core.query_relations(db, RelationQuery()) == []
    assert mnemosyne_core.get_stats(db).relation_count == 0

    _edge(graph, "l", "z", "left")
    _edge(graph, "r", "z", "right")
    other = "right" if first_incoming == "left" else "left"
    _edge(graph, "one", first_incoming, "end")
    _edge(graph, "two", other, "end")
    _edge(graph, "updated", first_incoming, "end", kind="imports")
    assert _check_path(graph, "start", "end") == ["z", "left", "end"]
    assert _check_path(graph, "start", "start") == ["a"]
    assert _check_path(graph, "z", "end") == ["z", "left", "end"]
    assert graph.query("path:end,start")["error"] == "No path found"
    assert mnemosyne_core.find_path(db, "end", "start") is None
    for start, end, role in (("bridge", "end", "Source"), ("start", "bridge", "Target")):
        assert graph.query(f"path:{start},{end}")["error"] == "Entity not found"
        with pytest.raises(ValueError, match=f"{role} entity not found: bridge"):
            mnemosyne_core.find_path(db, start, end)


def test_reads_follow_corrections_retraction_and_hidden_evidence(graph):
    from tests.test_lifecycle import change, entity, relation, source, token

    db = str(graph.db_path)
    source(graph, token(), [entity(status="draft"), entity("task")], [relation()])
    assert _check_path(graph, "project", "task") == ["project", "task"]
    correction = change(
        graph, "correct", property="status", value="approved", effective_scope={"kind": "claim"}
    )
    for status in ("approved", "draft"):
        if status == "draft":
            change(graph, "retract", record_id=correction["record_id"])
        rows = mnemosyne_core.query_entities(db, EntityQuery(search_term=status))
        assert [r.id for r in rows] == [r["id"] for r in graph.query(f"search:{status}")["results"]] == ["project"]
        assert json.loads(rows[0].properties) == graph.get_entity("project").properties
        assert json.loads(rows[0].properties)["status"] == status
    assert mnemosyne_core.query_entities(db, EntityQuery(search_term="approved")) == []

    change(graph, "exclude", identity="task")
    assert graph.query("search:task")["results"] == mnemosyne_core.query_entities(db, EntityQuery("task")) == []
    assert graph.query("relation:depends_on")["results"] == mnemosyne_core.query_relations(db, RelationQuery()) == []
    assert graph.query("path:project,task")["error"] == "Entity not found"
    with pytest.raises(ValueError, match="Target entity not found: task"):
        mnemosyne_core.find_path(db, "project", "task")
    _check_stats(graph)

    source(graph, token(revision=2, content="B"), [entity("replacement")])
    assert graph.query("search:draft")["results"] == []
    assert mnemosyne_core.query_entities(db, EntityQuery(search_term="draft")) == []
    assert [r.id for r in mnemosyne_core.query_entities(db, EntityQuery())] == ["replacement"]
    _check_stats(graph)


def test_graph_reads_are_not_active_only_evidence_search(graph):
    _function(graph, "retired")
    assert graph.tombstone_entity("retired", "replaced")
    assert graph.get_active_entities() == []
    rows = mnemosyne_core.query_entities(str(graph.db_path), EntityQuery(entity_type="function"))
    assert [r.id for r in rows] == [r["id"] for r in graph.query("entity:function")["results"]] == ["retired"]
    assert json.loads(rows[0].properties) == graph.get_entity("retired").properties
    _check_stats(graph)


def test_read_failures_are_not_absent_entities_or_zero_counts(graph, tmp_path):
    missing = tmp_path / "missing.db"
    with pytest.raises(RuntimeError):
        mnemosyne_core.get_stats(str(missing))
    assert not missing.exists()

    db = str(graph.db_path)
    graph.conn.execute("DROP TABLE relations")
    with pytest.raises(sqlite3.OperationalError, match="no such table: relations"):
        graph.get_stats()
    with pytest.raises(RuntimeError, match="no such table: relations"):
        mnemosyne_core.get_stats(db)
    graph.conn.execute("DROP TABLE entities")
    with pytest.raises(sqlite3.OperationalError, match="no such table: entities"):
        graph.query("path:a,b")
    with pytest.raises(RuntimeError, match="no such table: entities"):
        mnemosyne_core.find_path(db, "a", "b")
