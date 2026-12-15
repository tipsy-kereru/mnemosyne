"""
Integration tests for Rust core database module.

Tests the PyO3 bindings for database operations:
- execute_query
- batch_insert_entities
- batch_insert_relations
- batch_update_entities
"""

import json
import os
import sqlite3
import tempfile
from contextlib import closing

import pytest

import mnemosyne_core
from mnemosyne_core import (
    EntityInsert,
    RelationInsert,
    EntityUpdate,
    QueryResult,
    BatchResult,
)
from mnemosyne.graph import lifecycle
from mnemosyne.graph.hash_sync import compute_content_hash
from mnemosyne.graph.knowledge_graph import Entity, KnowledgeGraph, Relation
from mnemosyne.graph.lifecycle import LifecycleError, LifecycleStore


@pytest.fixture
def graph(tmp_path):
    with closing(KnowledgeGraph(str(tmp_path / "knowledge.db"))) as kg:
        yield kg


@pytest.fixture
def test_db(graph):
    return str(graph.db_path)


def _counts(result):
    return result.inserted, result.updated, result.failed


def _snapshot(graph):
    return {
        table: [dict(row) for row in graph.conn.execute(f"SELECT * FROM {table} ORDER BY id")]
        for table in ("entities", "relations", "entity_history", "lifecycle_state")
    }


@pytest.mark.parametrize("scope", [None, "project"])
@pytest.mark.parametrize("live_core", [None, mnemosyne_core], ids=["python", "rust"])
def test_graph_round_trip_matches_python(graph, tmp_path, scope, live_core, monkeypatch):
    """Compare each live writer with the standalone API using the same timestamps."""
    monkeypatch.setattr(lifecycle, "_native", live_core)
    path = str(tmp_path / "native.db")
    with closing(KnowledgeGraph(path)) as native:
        rows = []
        for identity in ("a", "b"):
            entity = graph.add_entity(
                Entity(identity, "function", "동명", {"label": identity}, "", ""), scope, "code"
            )
            rows.append(EntityInsert(
                entity.id, entity.type, entity.name, json.dumps(entity.properties),
                entity.created_at, entity.updated_at, scope_id=scope, source_channel="code",
            ))
        assert _counts(mnemosyne_core.batch_insert_entities(path, rows)) == (2, 0, 0)
        edge = graph.add_relation(Relation("r", "a", "b", "calls", {}, ""), scope, "code")
        relation = RelationInsert(
            "r", "a", "b", "calls", "{}", edge.created_at, scope_id=scope, source_channel="code"
        )
        assert _counts(mnemosyne_core.batch_insert_relations(path, [relation])) == (1, 0, 0)
        assert _snapshot(native) == _snapshot(graph)

        entity = graph.get_entity("a")
        entity.properties["changed"] = True
        graph.update_entity(entity, skip_if_unchanged=True, source_content="새 내용")
        update = EntityUpdate(
            "a", entity.type, entity.name, json.dumps(entity.properties), entity.updated_at,
            scope_id=scope, content_hash=compute_content_hash("새 내용"),
        )
        assert _counts(mnemosyne_core.batch_update_entities(path, [update], True)) == (0, 1, 0)
        graph.update_entity(entity, skip_if_unchanged=True, source_content="새 내용")
        update.updated_at = "must not persist"
        assert _counts(mnemosyne_core.batch_update_entities(path, [update], True)) == (0, 0, 0)

        edge.properties["weight"] = 2
        graph.update_relation(edge)
        relation.version = edge.version
        relation.properties = json.dumps(edge.properties)
        assert _counts(mnemosyne_core.batch_insert_relations(path, [relation])) == (0, 1, 0)
        assert _counts(mnemosyne_core.batch_insert_relations(path, [relation])) == (0, 0, 0)

    with closing(KnowledgeGraph(path)) as reopened:
        assert _snapshot(reopened) == _snapshot(graph)
        assert reopened.get_entity_history("a") == graph.get_entity_history("a")
        assert reopened.nx_graph["a"]["b"] == graph.nx_graph["a"]["b"]


def test_existing_python_row_preserves_metadata_and_rejects_conflicts(graph, test_db):
    original = graph.add_entity(Entity("a", "function", "legacy", {}, "", ""), "s", "code")
    graph.update_entity(original, source_content="source")
    row = EntityInsert("a", "function", "changed", "{}", "new", "later", 3, scope_id="s")
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, [row])) == (0, 1, 0)
    before = _snapshot(graph)
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, [row])) == (0, 0, 0)
    row.name = "conflict"
    for version in (2, 3, 5):
        row.version = version
        assert _counts(mnemosyne_core.batch_insert_entities(test_db, [row])) == (0, 0, 1)
    assert _snapshot(graph) == before

    update = EntityUpdate("a", "function", "changed again", "{}", "latest", scope_id="s")
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [update], True)) == (0, 1, 0)
    saved = _snapshot(graph)["entities"][0]
    assert saved["version"] == 4 and saved["created_at"] == original.created_at
    assert saved["source_channel"] == "code" and saved["scope_id"] == "s"
    assert saved["content_hash"] == compute_content_hash("source")
    assert [r["version"] for r in graph.get_entity_history("a")] == [4, 3, 2, 1]


def test_batch_denies_scope_channel_and_endpoint_collisions(graph, test_db):
    for identity, scope, channel in (
        ("a", "s", "code"), ("b", "s", "code"), ("other", "t", "code"),
        ("global", None, "legacy"), ("hidden", "s", "work-slack"), ("dead", "s", "code"),
    ):
        graph.add_entity(Entity(identity, "function", "same", {}, "", ""), scope, channel)
    graph.tombstone_entity("dead")
    graph.add_relation(Relation("r", "a", "b", "calls", {}, ""), "s")
    graph.add_relation(Relation("hidden-r", "a", "b", "calls", {}, ""), "s", "work-slack")
    before = _snapshot(graph)
    for identity, scope in (("a", None), ("other", "s"), ("global", "s"), ("hidden", "s"), ("dead", "s")):
        row = EntityInsert(identity, "function", "bad", "{}", "", "", 2, scope)
        update = EntityUpdate(identity, "function", "bad", "{}", "", scope)
        assert _counts(mnemosyne_core.batch_insert_entities(test_db, [row])) == (0, 0, 1)
        assert _counts(mnemosyne_core.batch_update_entities(test_db, [update], False)) == (0, 0, 1)
    for identity, source, target, kind, channel in (
        ("new", "a", "other", "calls", "code"), ("new", "global", "a", "calls", "code"),
        ("new", "hidden", "b", "calls", "code"), ("new", "a", "dead", "calls", "code"),
        ("new", "a", "missing", "calls", "code"), ("new", "a", "b", "calls", "work-slack"),
        ("r", "b", "a", "calls", "code"), ("r", "a", "b", "cites", "code"),
        ("hidden-r", "a", "b", "calls", "code"),
    ):
        edge = RelationInsert(identity, source, target, kind, "{}", "", 2, "s", channel)
        assert _counts(mnemosyne_core.batch_insert_relations(test_db, [edge])) == (0, 0, 1)
    first = RelationInsert("new", "a", "b", "calls", "{}", "", scope_id="s")
    conflict = RelationInsert("new", "a", "b", "calls", '{"weight":2}', "", scope_id="s")
    assert _counts(mnemosyne_core.batch_insert_relations(test_db, [first, conflict])) == (0, 0, 2)
    assert _snapshot(graph) == before


@pytest.mark.parametrize("properties", [
    '{"tombstoned_at":"now"}',
    '{"tombstoned_at":null}',
    r'{"extra":1,"tombstoned\u005fat":false}',
    r'{"\u0074ombstoned_at":null,"tombstoned_at":1}',
])
def test_batch_rejects_incoming_tombstones_before_writes_or_hash_skip(graph, test_db, properties):
    for identity in ("a", "b"):
        graph.add_entity(Entity(identity, "function", identity, {}, "", ""))
    graph.update_entity(graph.get_entity("a"), source_content="same")
    before = _snapshot(graph)
    rows = [
        EntityInsert("ok", "function", "ok", "{}", "", ""),
        EntityInsert("bad", "function", "bad", properties, "", ""),
    ]
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, rows)) == (0, 0, 2)
    update = EntityUpdate("a", "function", "bad", properties, "", content_hash=compute_content_hash("same"))
    for skip in (False, True):
        assert _counts(mnemosyne_core.batch_update_entities(test_db, [update], skip)) == (0, 0, 1)
    edges = [
        RelationInsert("ok", "a", "b", "calls", "{}", ""),
        RelationInsert("bad", "a", "b", "calls", properties, ""),
    ]
    assert _counts(mnemosyne_core.batch_insert_relations(test_db, edges)) == (0, 0, 2)
    assert _snapshot(graph) == before
    rows[1].properties = '{"nested":{"tombstoned_at":null},"label":"tombstoned_at"}'
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, rows)) == (2, 0, 0)


def test_batch_cannot_clear_stored_tombstones_or_link_dead_endpoints(graph, test_db):
    for identity in ("a", "b", "dead"):
        graph.add_entity(Entity(identity, "function", identity, {}, "", ""))
    graph.add_relation(Relation("r", "a", "b", "calls", {"tombstoned_at": None}, ""))
    escaped = r'{"\u0074ombstoned_at":null}'
    with graph.conn:
        graph.conn.execute("UPDATE entities SET properties=? WHERE id='dead'", (escaped,))
    before = _snapshot(graph)
    update = EntityUpdate("dead", "function", "revived", "{}", "")
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [update], False)) == (0, 0, 1)
    for edge in (
        RelationInsert("r", "a", "b", "calls", "{}", "", 2),
        RelationInsert("new", "a", "dead", "calls", "{}", ""),
    ):
        assert _counts(mnemosyne_core.batch_insert_relations(test_db, [edge])) == (0, 0, 1)
    assert _snapshot(graph) == before


def test_batch_channel_conflicts_precede_replays_and_hash_skips(graph, test_db):
    for identity in ("a", "b"):
        graph.add_entity(Entity(identity, "function", identity, {}, "", ""), source_channel="code")
    graph.update_entity(graph.get_entity("a"), source_content="same")
    graph.add_relation(Relation("r", "a", "b", "calls", {}, ""), source_channel="code")
    before = _snapshot(graph)
    row = EntityInsert("a", "function", "a", "{}", "", "", 2, source_channel="notes")
    edge = RelationInsert("r", "a", "b", "calls", "{}", "", source_channel="notes")
    for version in (1, 2):
        row.version, edge.version = version + 1, version
        assert _counts(mnemosyne_core.batch_insert_entities(test_db, [row])) == (0, 0, 1)
        assert _counts(mnemosyne_core.batch_insert_relations(test_db, [edge])) == (0, 0, 1)
    updates = [
        EntityUpdate("b", "function", "changed", "{}", ""),
        EntityUpdate("a", "function", "a", "{}", "", source_channel="notes",
                     content_hash=compute_content_hash("same")),
    ]
    for skip in (False, True):
        assert _counts(mnemosyne_core.batch_update_entities(test_db, updates, skip)) == (0, 0, 2)
    assert _snapshot(graph) == before
    edge.source_channel = "legacy"
    assert _counts(mnemosyne_core.batch_insert_relations(test_db, [edge])) == (0, 1, 0)
    assert graph.get_relation("r").source_channel == "code"


def test_batch_respects_registered_isolated_scope_even_for_ordinary_rows(graph, test_db):
    with graph.conn:
        graph.conn.execute(
            "INSERT INTO scopes(id,scope_type,name,source_channel,created_at) "
            "VALUES ('private','project','private','work-slack','')"
        )
    for identity in ("a", "b"):
        graph.add_entity(Entity(identity, "function", identity, {}, "", ""), "private", "code")
    before = _snapshot(graph)
    row = EntityInsert("c", "function", "c", "{}", "", "", scope_id="private")
    update = EntityUpdate("a", "function", "changed", "{}", "", scope_id="private")
    edge = RelationInsert("r", "a", "b", "calls", "{}", "", scope_id="private")
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, [row])) == (0, 0, 1)
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [update], False)) == (0, 0, 1)
    assert _counts(mnemosyne_core.batch_insert_relations(test_db, [edge])) == (0, 0, 1)
    assert _snapshot(graph) == before


def test_raw_sql_is_not_a_scoped_graph_query(graph, test_db):
    graph.add_entity(Entity("hidden", "function", "private", {}, "", ""), "s", "work-slack")
    assert graph.get_entity("hidden") is None
    query = "SELECT id,scope_id,content_hash FROM entities WHERE id=?"
    raw = mnemosyne_core.execute_query(test_db, query, ["hidden"])
    assert json.loads(raw.rows) == [dict(graph.conn.execute(query, ("hidden",)).fetchone())]
    with pytest.raises(sqlite3.OperationalError, match="no such table"):
        graph.conn.execute("SELECT * FROM absent")
    with pytest.raises(RuntimeError, match="no such table"):
        mnemosyne_core.execute_query(test_db, "SELECT * FROM absent", None)


def test_batch_cannot_overwrite_correction_or_resurrect_excluded_ids(graph, test_db):
    for identity in ("a", "b", "removed"):
        graph.add_entity(Entity(identity, "function", identity, {}, "", ""))
    graph.add_relation(Relation("r", "a", "b", "calls", {}, ""))
    store = LifecycleStore(graph)
    for kind, identity, action in (
        ("entity", "a", "correct"), ("relation", "r", "exclude"), ("entity", "removed", "exclude"),
    ):
        change = {"target_kind": kind, "target_id": identity, "scope_id": None, "action": action}
        if action == "correct":
            change.update(property="status", value="corrected", effective_scope={"kind": "claim"})
        store.apply({
            "action": "approve", "actor": "owner", "approval_id": identity,
            "expected_generation": store.status()["generation"], "change": change,
        })
        store.apply({"action": "execute", "actor": "owner", "approval_id": identity, "job_id": identity})

    assert graph.get_entity("a").properties["status"] == "corrected"
    assert graph.get_relation("r") is None and graph.get_entity("removed") is None
    before = _snapshot(graph)
    removed = EntityInsert("removed", "function", "bad", "{}", "", "")
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, [removed])) == (0, 0, 1)
    with pytest.raises(LifecycleError, match="lifecycle-managed"):
        graph.update_entity(graph.get_entity("a"))
    update = EntityUpdate("a", "function", "bad", "{}", "")
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [update], False)) == (0, 0, 1)
    edge = RelationInsert("r", "a", "b", "calls", "{}", "")
    assert _counts(mnemosyne_core.batch_insert_relations(test_db, [edge])) == (0, 0, 1)
    assert _snapshot(graph) == before


@pytest.mark.parametrize("damage", [
    "DROP TABLE lifecycle_managed",
    "DROP TABLE lifecycle_state",
    "DROP TABLE lifecycle_approvals",
    "DROP TRIGGER lifecycle_dirty_entities_insert",
    "DROP TRIGGER lifecycle_guard_relations_update",
    "DELETE FROM lifecycle_state",
    "UPDATE lifecycle_state SET writing=1",
])
def test_batch_fails_closed_on_incomplete_or_open_lifecycle(graph, test_db, damage):
    for identity in ("a", "b"):
        graph.add_entity(Entity(identity, "function", identity, {}, "", ""))
    with graph.conn:
        graph.conn.execute(damage)
    with pytest.raises(RuntimeError):
        mnemosyne_core.batch_insert_entities(test_db, [EntityInsert("c", "function", "c", "{}", "", "")])
    with pytest.raises(RuntimeError):
        mnemosyne_core.batch_update_entities(test_db, [EntityUpdate("a", "function", "bad", "{}", "")], False)
    with pytest.raises(RuntimeError):
        mnemosyne_core.batch_insert_relations(test_db, [RelationInsert("r", "a", "b", "calls", "{}", "")])
    assert graph.get_entity("c") is None and graph.get_entity_history("c") == []
    assert graph.get_entity("a").name == "a" and len(graph.get_entity_history("a")) == 1
    assert graph.get_relation("r") is None


def test_batch_only_invalidates_pending_approval_after_commit(graph, test_db):
    graph.add_entity(Entity("a", "function", "a", {}, "", ""))
    store = LifecycleStore(graph)
    store.apply({
        "action": "approve", "actor": "owner", "approval_id": "approval",
        "expected_generation": store.status()["generation"],
        "change": {"action": "exclude", "target_kind": "entity", "target_id": "a", "scope_id": None},
    })
    before = _snapshot(graph)
    good = EntityUpdate("a", "function", "changed", "{}", "")
    bad = EntityUpdate("a", "function", "bad", '{"tombstoned_at":null}', "")
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [good, bad], False)) == (0, 0, 2)
    assert _snapshot(graph) == before
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [good], False)) == (0, 1, 0)
    assert store.status() == {"generation": before["lifecycle_state"][0]["generation"] + 1, "wiki_dirty": True}
    with pytest.raises(LifecycleError, match="stale"):
        store.apply({"action": "execute", "actor": "owner", "approval_id": "approval", "job_id": "job"})
    assert graph.get_entity("a").name == "changed"


def test_rejected_batch_has_no_partial_rows_or_history(graph, test_db):
    good = EntityInsert("ok", "function", "ok", "{}", "", "")
    for bad in (
        EntityInsert("bad", "function", "bad", "{", "", ""),
        EntityInsert("bad", "function", "bad", "[]", "", ""),
        EntityInsert("bad", "function", "bad", "{}", "", "", source_channel="work-slack"),
    ):
        assert _counts(mnemosyne_core.batch_insert_entities(test_db, [good, bad])) == (0, 0, 2)
        assert graph.get_entity("ok") is None and graph.get_entity_history("ok") == []
    with pytest.raises(KeyError):
        graph.update_entity(Entity("absent", "function", "absent", {}, "", ""))
    missing = EntityUpdate("absent", "function", "absent", "{}", "")
    assert _counts(mnemosyne_core.batch_update_entities(test_db, [missing], False)) == (0, 0, 1)


@pytest.mark.parametrize("failure", ["ABORT", "ROLLBACK"])
def test_history_failure_rolls_back_and_allows_retry(graph, test_db, failure):
    graph.conn.execute(f"""
        CREATE TRIGGER fail_history BEFORE INSERT ON entity_history WHEN NEW.entity_id='b'
        BEGIN SELECT RAISE({failure}, 'history failed'); END
    """)
    before = _snapshot(graph)
    rows = [EntityInsert(i, "function", i, "{}", "", "") for i in ("a", "b", "c")]
    with pytest.raises(RuntimeError, match="history failed"):
        mnemosyne_core.batch_insert_entities(test_db, rows)
    assert _snapshot(graph) == before
    graph.conn.execute("DROP TRIGGER fail_history")
    assert _counts(mnemosyne_core.batch_insert_entities(test_db, rows)) == (3, 0, 0)
    assert [r["entity_id"] for r in _snapshot(graph)["entity_history"]] == ["a", "b", "c"]


def test_batch_does_not_create_or_upgrade_unknown_db(tmp_path):
    path = tmp_path / "absent.db"
    row = EntityInsert("a", "function", "a", "{}", "", "")
    with pytest.raises(RuntimeError):
        mnemosyne_core.batch_insert_entities(str(path), [row])
    assert not path.exists()
    path.touch()
    with pytest.raises(RuntimeError, match="no such table"):
        mnemosyne_core.batch_insert_entities(str(path), [row])
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute("SELECT name FROM sqlite_master").fetchall() == []


class TestRustCoreDatabase:
    """Test Rust core database module."""

    def test_execute_query_basic(self, test_db):
        """Test execute_query returns correct results."""
        conn = sqlite3.connect(test_db)
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            ("e1", "function", "testFunc", "{}", "2024-01-01", "2024-01-01"),
        )
        conn.commit()
        conn.close()

        result = mnemosyne_core.execute_query(
            test_db,
            "SELECT * FROM entities",
            None,
        )

        assert isinstance(result, QueryResult)
        assert result.row_count == 1

        rows = json.loads(result.rows)
        assert len(rows) == 1
        assert rows[0]["id"] == "e1"
        assert rows[0]["name"] == "testFunc"

    def test_execute_query_with_params(self, test_db):
        """Test execute_query with parameterized query."""
        conn = sqlite3.connect(test_db)
        for i in range(3):
            conn.execute(
                "INSERT INTO entities (id, type, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
                (f"e{i}", "entity", f"Entity{i}", "2024-01-01", "2024-01-01"),
            )
        conn.commit()
        conn.close()

        result = mnemosyne_core.execute_query(
            test_db,
            "SELECT * FROM entities WHERE name = ?",
            ["Entity1"],
        )

        assert result.row_count == 1

        rows = json.loads(result.rows)
        assert rows[0]["id"] == "e1"

    def test_batch_insert_entities_new(self, test_db):
        """Test batch_insert_entities with new entities."""
        entities = [
            EntityInsert(
                id="e1",
                entity_type="function",
                name="testFunc1",
                properties="{}",
                created_at="2024-01-01T00:00:00Z",
                updated_at="2024-01-01T00:00:00Z",
                version=1,
                scope_id=None,
                source_channel="rust",
                content_hash=None,
            ),
            EntityInsert(
                id="e2",
                entity_type="class",
                name="TestClass",
                properties='{"methods": 5}',
                created_at="2024-01-01T00:00:00Z",
                updated_at="2024-01-01T00:00:00Z",
                version=1,
                scope_id="s1",
                source_channel="rust",
                content_hash=None,
            ),
        ]

        result = mnemosyne_core.batch_insert_entities(test_db, entities)

        assert isinstance(result, BatchResult)
        assert result.inserted == 2
        assert result.updated == 0
        assert result.failed == 0

        # Verify in database
        conn = sqlite3.connect(test_db)
        conn.row_factory = sqlite3.Row
        count = conn.execute("SELECT COUNT(*) FROM entities").fetchone()[0]
        assert count == 2

        row = conn.execute("SELECT * FROM entities WHERE id = 'e2'").fetchone()
        assert row["name"] == "TestClass"
        assert row["scope_id"] == "s1"
        conn.close()

    def test_batch_insert_entities_update_existing(self, test_db):
        """Test batch_insert_entities updates existing entities."""
        # First insert
        conn = sqlite3.connect(test_db)
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at, version) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ("e1", "function", "oldName", "{}", "2024-01-01", "2024-01-01", 1),
        )
        conn.commit()
        conn.close()

        # Update via batch_insert
        entities = [
            EntityInsert(
                id="e1",
                entity_type="function",
                name="newName",
                properties='{"changed": true}',
                created_at="2024-01-01T00:00:00Z",
                updated_at="2024-01-02T00:00:00Z",
                version=2,
                scope_id=None,
                source_channel="rust",
                content_hash=None,
            ),
        ]

        result = mnemosyne_core.batch_insert_entities(test_db, entities)

        assert result.inserted == 0
        assert result.updated == 1
        assert result.failed == 0

        # Verify update
        conn = sqlite3.connect(test_db)
        conn.row_factory = sqlite3.Row
        row = conn.execute("SELECT * FROM entities WHERE id = 'e1'").fetchone()
        assert row["name"] == "newName"
        assert row["version"] == 2
        conn.close()

    def test_batch_insert_relations(self, test_db):
        """Test batch_insert_relations."""
        # First insert entities
        conn = sqlite3.connect(test_db)
        for eid, scope in [("e1", None), ("e0", None), ("e2", "s1"), ("e3", "s1")]:
            conn.execute(
                "INSERT INTO entities (id, type, name, created_at, updated_at, scope_id) VALUES (?, ?, ?, ?, ?, ?)",
                (eid, "entity", f"Entity{eid}", "2024-01-01", "2024-01-01", scope),
            )
        conn.commit()
        conn.close()

        # Insert relations
        relations = [
            RelationInsert(
                id="r1",
                source_id="e1",
                target_id="e0",
                relation_type="connected_to",
                properties="{}",
                created_at="2024-01-01T00:00:00Z",
                version=1,
                scope_id=None,
                source_channel="rust",
            ),
            RelationInsert(
                id="r2",
                source_id="e2",
                target_id="e3",
                relation_type="depends_on",
                properties="{}",
                created_at="2024-01-01T00:00:00Z",
                version=1,
                scope_id="s1",
                source_channel="python",
            ),
        ]

        result = mnemosyne_core.batch_insert_relations(test_db, relations)

        assert result.inserted == 2
        assert result.updated == 0
        assert result.failed == 0

        # Verify
        conn = sqlite3.connect(test_db)
        conn.row_factory = sqlite3.Row
        count = conn.execute("SELECT COUNT(*) FROM relations").fetchone()[0]
        assert count == 2

        row = conn.execute("SELECT * FROM relations WHERE id = 'r2'").fetchone()
        assert row["source_id"] == "e2"
        assert row["scope_id"] == "s1"
        conn.close()

    def test_batch_update_entities_basic(self, test_db):
        """Test batch_update_entities updates entities."""
        # Insert initial entity
        conn = sqlite3.connect(test_db)
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at, content_hash) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ("e1", "function", "oldName", "{}", "2024-01-01", "2024-01-01", "hash1"),
        )
        conn.commit()
        conn.close()

        # Update
        updates = [
            EntityUpdate(
                id="e1",
                entity_type="function",
                name="newName",
                properties='{"updated": true}',
                updated_at="2024-01-02T00:00:00Z",
                scope_id=None,
                source_channel="rust",
                content_hash="hash2",
            ),
        ]

        result = mnemosyne_core.batch_update_entities(test_db, updates, skip_unchanged=False)

        assert result.updated == 1
        assert result.failed == 0

        # Verify
        conn = sqlite3.connect(test_db)
        conn.row_factory = sqlite3.Row
        row = conn.execute("SELECT * FROM entities WHERE id = 'e1'").fetchone()
        assert row["name"] == "newName"
        assert row["content_hash"] == "hash2"
        conn.close()

    def test_batch_update_entities_skip_unchanged(self, test_db):
        """Test batch_update_entities with skip_unchanged optimization."""
        # Insert entity with content_hash
        conn = sqlite3.connect(test_db)
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at, content_hash) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ("e1", "function", "testFunc", "{}", "2024-01-01", "2024-01-01", "hash1"),
        )
        conn.commit()
        conn.close()

        # Try to update with same hash (should skip)
        updates = [
            EntityUpdate(
                id="e1",
                entity_type="function",
                name="testFunc",
                properties="{}",
                updated_at="2024-01-02T00:00:00Z",
                scope_id=None,
                source_channel="rust",
                content_hash="hash1",  # Same hash
            ),
        ]

        result = mnemosyne_core.batch_update_entities(test_db, updates, skip_unchanged=True)

        assert result.updated == 0  # Should be skipped
        assert result.failed == 0

        # Verify unchanged
        conn = sqlite3.connect(test_db)
        conn.row_factory = sqlite3.Row
        row = conn.execute("SELECT updated_at FROM entities WHERE id = 'e1'").fetchone()
        assert row["updated_at"] == "2024-01-01"  # Should not be updated
        conn.close()

    def test_batch_update_entities_with_different_hash(self, test_db):
        """Test batch_update_entities updates when hash differs."""
        # Insert entity with content_hash
        conn = sqlite3.connect(test_db)
        conn.execute(
            "INSERT INTO entities (id, type, name, properties, created_at, updated_at, content_hash) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ("e1", "function", "testFunc", "{}", "2024-01-01", "2024-01-01", "hash1"),
        )
        conn.commit()
        conn.close()

        # Update with different hash (should update)
        updates = [
            EntityUpdate(
                id="e1",
                entity_type="function",
                name="testFunc",
                properties="{}",
                updated_at="2024-01-02T00:00:00Z",
                scope_id=None,
                source_channel="rust",
                content_hash="hash2",  # Different hash
            ),
        ]

        result = mnemosyne_core.batch_update_entities(test_db, updates, skip_unchanged=True)

        assert result.updated == 1
        assert result.failed == 0

        # Verify updated
        conn = sqlite3.connect(test_db)
        conn.row_factory = sqlite3.Row
        row = conn.execute("SELECT updated_at, content_hash FROM entities WHERE id = 'e1'").fetchone()
        assert row["updated_at"] == "2024-01-02T00:00:00Z"
        assert row["content_hash"] == "hash2"
        conn.close()

    def test_batch_insert_mixed_insert_update(self, test_db):
        """Test batch_insert_entities with mixed insert and update."""
        # Insert one existing entity
        conn = sqlite3.connect(test_db)
        conn.execute(
            "INSERT INTO entities (id, type, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
            ("e1", "entity", "Entity1", "2024-01-01", "2024-01-01"),
        )
        conn.commit()
        conn.close()

        # Batch with one existing (update) and one new (insert)
        entities = [
            EntityInsert(
                id="e1",
                entity_type="entity",
                name="Entity1",
                properties="{}",
                created_at="2024-01-01T00:00:00Z",
                updated_at="2024-01-02T00:00:00Z",
                version=2,
                scope_id=None,
                source_channel="rust",
                content_hash=None,
            ),
            EntityInsert(
                id="e2",
                entity_type="entity",
                name="Entity2",
                properties="{}",
                created_at="2024-01-01T00:00:00Z",
                updated_at="2024-01-01T00:00:00Z",
                version=1,
                scope_id=None,
                source_channel="rust",
                content_hash=None,
            ),
        ]

        result = mnemosyne_core.batch_insert_entities(test_db, entities)

        assert result.inserted == 1
        assert result.updated == 1
        assert result.failed == 0

    def test_execute_query_empty_result(self, test_db):
        """Test execute_query returns empty result for no matches."""
        result = mnemosyne_core.execute_query(
            test_db,
            "SELECT * FROM entities",
            None,
        )

        assert result.row_count == 0

        rows = json.loads(result.rows)
        assert len(rows) == 0

    def test_execute_query_aggregate(self, test_db):
        """Test execute_query with aggregate functions."""
        conn = sqlite3.connect(test_db)
        for i in range(5):
            conn.execute(
                "INSERT INTO entities (id, type, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
                (f"e{i}", "entity", f"Entity{i}", "2024-01-01", "2024-01-01"),
            )
        conn.commit()
        conn.close()

        result = mnemosyne_core.execute_query(
            test_db,
            "SELECT COUNT(*) as count, type FROM entities GROUP BY type",
            None,
        )

        assert result.row_count == 1

        rows = json.loads(result.rows)
        assert rows[0]["count"] == 5
        assert rows[0]["type"] == "entity"


class TestRustCoreDatabaseEmpty:
    """Test database module with empty database."""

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
                source_channel TEXT DEFAULT 'legacy',
                content_hash TEXT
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

    def test_standalone_legacy_table_preserves_sql_nulls(self, empty_db):
        with closing(sqlite3.connect(empty_db)) as conn:
            conn.execute(
                "INSERT INTO entities (id,type,name,created_at,updated_at,source_channel) "
                "VALUES ('a','function','old','then','then',NULL)"
            )
            conn.commit()
            update = EntityUpdate("a", "function", "changed", "{}", "now")
            assert _counts(mnemosyne_core.batch_update_entities(empty_db, [update], True)) == (0, 1, 0)
            assert conn.execute(
                "SELECT name,version,scope_id,source_channel,content_hash FROM entities"
            ).fetchone() == ("changed", 2, None, None, None)
            assert conn.execute(
                "SELECT 1 FROM sqlite_master WHERE name='entity_history'"
            ).fetchone() is None

    def test_batch_insert_empty(self, empty_db):
        """Test batch operations on empty database."""
        result = mnemosyne_core.batch_insert_entities(empty_db, [])
        assert result.inserted == 0
        assert result.updated == 0
        assert result.failed == 0

    def test_batch_relations_empty(self, empty_db):
        """Test batch relations on empty database."""
        result = mnemosyne_core.batch_insert_relations(empty_db, [])
        assert result.inserted == 0
        assert result.updated == 0
        assert result.failed == 0
