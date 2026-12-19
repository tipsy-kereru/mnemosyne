"""Real-wheel checks at the live SQLite boundary, including mixed-version writers."""

import json
import sqlite3
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier

import pytest
from mnemosyne_core import install_sqlite_driver, lifecycle_apply

from mnemosyne.graph import lifecycle
from mnemosyne.graph.knowledge_graph import Entity, KnowledgeGraph, Relation
from mnemosyne.graph.lifecycle import LifecycleError, LifecycleStore
from tests.test_lifecycle import change, entity, observe, relation, replace, source, token


@pytest.fixture
def graph(tmp_path):
    with closing(KnowledgeGraph(str(tmp_path / "knowledge.db"))) as kg:
        yield kg


def test_document_parser_and_chunks_match_without_wheel(monkeypatch, tmp_path):
    from mnemosyne.extraction.longdoc.tree_indexer import split_markdown
    from mnemosyne.ingest.documents import collect_files, snapshot
    from mnemosyne.ingest.llm_extractor import LLMExtractor

    assert lifecycle._native.GRAPH_DOCUMENT_FORMAT == 1
    sample = tmp_path / "경로.MD"
    sample.write_bytes("문서\r\n".encode())
    (tmp_path / ".hidden.md").write_bytes(b"skip")
    (tmp_path / "out").mkdir()
    (tmp_path / "out" / "result.md").write_bytes(b"skip")

    def read():
        rows = []
        for text in ("", "  ", "앞말\n# 한글\n가 나 다\n## Empty\n# End\n", "##   \n", "a\r\n# H\r\nb",
                     "####### not a heading", "단락\n\n두 번째\n\n" * 3, "\U00020000가나다\n\n  "):
            rows.append((split_markdown(text), [LLMExtractor._chunk(text, n) for n in (1, 2, 5, 10)]))
        assert collect_files(tmp_path, {".md"}, [tmp_path / "out"]) == [sample]
        with pytest.raises(OSError):
            snapshot(sample, 2)
        return rows, snapshot(sample, sample.stat().st_size)

    actual = read()
    monkeypatch.setattr(lifecycle, "_native", None)
    assert actual == read()


@pytest.mark.parametrize("use_native", [True, False])
def test_document_scope_atomic_retry_and_cross_engine_resume(graph, tmp_path, monkeypatch, use_native):
    from mnemosyne.ingest.documents import index_documents, index_path

    core = lifecycle._native
    scope = graph.create_scope("project", "document test").id
    monkeypatch.setattr(lifecycle, "_native", core if use_native else None)
    note = tmp_path / "local.markdown"
    note.write_bytes(f"\ufeff---\r\nscope_id: '{scope}'\r\n---\r\n# A\r\nfirsttoken\r\n# A\r\nsecondtoken".encode())
    with pytest.raises(ValueError, match="scope"):
        index_documents(graph, note)
    initial = index_path(graph.db_path, note, scope_id=scope, dry_run=True)
    assert initial["entities"] == 4 and initial["relations"] == 3
    assert not graph.query("search:firsttoken")["results"]
    assert index_documents(graph, note, scope_id=scope) == initial
    assert graph.query("search:firsttoken")["results"]
    with pytest.raises(ValueError, match="channel"):
        index_documents(graph, note, scope_id=scope, source_channel="different")
    monkeypatch.setattr(lifecycle, "_native", None if use_native else core)
    assert index_documents(graph, note, scope_id=scope)["unchanged"] == 1
    note.write_text("# A\nreplacementtoken", encoding="utf-8")
    graph.conn.executescript("""CREATE TRIGGER fail_job BEFORE INSERT ON lifecycle_jobs
                                BEGIN SELECT RAISE(ABORT,'no job'); END;""")
    with pytest.raises(sqlite3.Error, match="no job"):
        index_documents(graph, note, scope_id=scope)
    assert graph.query("search:secondtoken")["results"]
    assert not graph.query("search:replacementtoken")["results"]
    assert graph.conn.execute("SELECT revision FROM lifecycle_sources").fetchone()[0] == 1
    graph.conn.execute("DROP TRIGGER fail_job")
    assert index_path(graph.db_path, note, scope_id=scope)["changed"] == 1
    assert not graph.query("search:secondtoken")["results"]
    note.unlink()
    assert index_documents(graph, tmp_path, scope_id=scope)["total"] == 0
    assert graph.query("search:replacementtoken")["results"]
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_versions").fetchone()[0] == 2


def test_document_redaction_before_splitting_and_invalid_input(graph, tmp_path):
    from mnemosyne.extraction.longdoc.security import redact
    from mnemosyne.ingest.documents import index_documents

    file = tmp_path / "records.md"
    body = ("가" * 1196 + "whsec_examplevalue\npostgres://user:secret@host\n"
            "-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----\n"
            "ghp_" + "a" * 36 + "\nAKIA" + "0" * 16 + "\n"
            "eyJ0123456789.1234567890.1234567890\nxoxb-token\n"
            "Bearer " + "x" * 21 + "\nPASSWORD=private\nsessionid=" + "s" * 20)
    file.write_text(body, encoding="utf-8")
    assert index_documents(graph, file)["relations"] == 2
    parts = [json.loads(row[0]) for row in graph.conn.execute(
        "SELECT payload FROM lifecycle_evidence WHERE kind='entity' AND json_extract(payload,'$.type')='section' "
        "ORDER BY json_extract(payload,'$.properties.part')"
    )]
    assert "".join(p["excerpt"] for p in parts) == redact(body)
    for invalid in (b"a\0b", b"\xff", b"# Header\n" * 5001):
        file.write_bytes(invalid)
        with pytest.raises(ValueError):
            index_documents(graph, file)
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_versions").fetchone()[0] == 1


def test_registry_respects_live_transaction_and_closed_gate(graph):
    assert lifecycle._native.GRAPH_REGISTRY_FORMAT == 1
    key = graph.register_project("hash", "root", "/local", metadata={"value": 2**82})
    assert graph.get_scope(key).metadata == {"value": 2**82}
    graph.conn.execute("UPDATE scopes SET name='pending' WHERE id=?", (key,))
    assert graph.get_scope(key).name == "pending"
    with pytest.raises(ValueError, match="existing transaction"):
        graph.create_scope("topic", "child", key)
    with pytest.raises(ValueError, match="existing transaction"):
        graph.unregister_project("hash")
    assert graph.conn.in_transaction
    graph.conn.rollback()
    assert graph.get_scope(key).name == "root"
    graph.conn.execute("DROP TRIGGER lifecycle_guard_entities_update")
    with pytest.raises(ValueError, match="incomplete lifecycle"):
        graph.unregister_project("hash")
    assert graph.get_project_by_hash("hash")["scope_id"] == key


def test_registry_concurrent_registration_across_handles(tmp_path):
    path = str(tmp_path / "registry.db")
    start = Barrier(2)
    with closing(KnowledgeGraph(path)) as first, closing(KnowledgeGraph(path)) as second:
        def register(kg):
            start.wait(timeout=5)
            return kg.register_project("same", "공동", "/project")

        with ThreadPoolExecutor(2) as workers:
            a, b = workers.map(register, (first, second))
        assert a == b == first.get_project_scope_id("/project")
        assert first.conn.execute("SELECT count(*) FROM scopes").fetchone()[0] == 1
        assert second.get_scope(a).name == "공동"


def test_backup_snapshot_reopens_with_managed_rows(graph, tmp_path):
    import shutil

    assert lifecycle._native.GRAPH_MIGRATION_FORMAT == 1
    source(graph, token(), [entity(status="verified")])
    expected = LifecycleStore(graph).status()
    path = lifecycle._native.backup_graph(graph.conn)
    restored = tmp_path / "restored.db"
    shutil.copyfile(path, restored)
    with closing(KnowledgeGraph(str(restored))) as kg:
        assert kg.lifecycle_backup_path is None
        assert LifecycleStore(kg).status() == expected
        assert kg.get_entity("project").properties["status"] == "verified"
        with pytest.raises(sqlite3.IntegrityError):
            kg.conn.execute("DELETE FROM entities WHERE id='project'")


def test_interrupted_migration_recovers_and_retries(tmp_path):
    from scripts.smoke_native import seed_legacy

    path = tmp_path / "legacy.db"
    with closing(sqlite3.connect(path)) as conn:
        seed_legacy(conn, 2)
        original = conn.execute("SELECT * FROM entities ORDER BY id").fetchall()
    # Terminate the writer after graph ALTERs and FTS backfill, before lifecycle DDL.
    code = """
import os, sqlite3, sys, mnemosyne_core as core
conn = sqlite3.connect(sys.argv[1])
cache = core.install_sqlite_driver(conn)
def stop(action, name, *args):
    if action == sqlite3.SQLITE_CREATE_TABLE and name == 'lifecycle_state':
        os._exit(73)
    return sqlite3.SQLITE_OK
conn.set_authorizer(stop)
core.migrate_graph(conn)
"""
    assert subprocess.run([sys.executable, "-c", code, str(path)], timeout=15).returncode == 73
    backup, = tmp_path.glob("legacy.db.pre-lifecycle-*.bak")
    for db in (path, backup):
        with closing(sqlite3.connect(db)) as conn:
            assert conn.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert conn.execute("SELECT * FROM entities ORDER BY id").fetchall() == original
            assert not conn.execute("SELECT 1 FROM sqlite_master WHERE name='entity_fts'").fetchone()
    with closing(KnowledgeGraph(str(path))) as kg:
        assert kg.lifecycle_backup_path and kg.lifecycle_backup_path != str(backup)
        assert kg.get_entity("1").version == 3
        assert LifecycleStore(kg).status()["generation"] == 0


def test_migration_does_not_join_or_commit_callers_transaction(tmp_path):
    from scripts.smoke_native import seed_legacy

    with closing(sqlite3.connect(tmp_path / "legacy.db")) as conn:
        seed_legacy(conn, 2)
        cache = install_sqlite_driver(conn)
        conn.execute("PRAGMA synchronous=NORMAL")
        conn.execute("DELETE FROM entities")
        with pytest.raises(ValueError, match="existing transaction"):
            lifecycle._native.migrate_graph(conn)
        assert conn.in_transaction and not list(tmp_path.glob("*.bak"))
        conn.rollback()
        conn.set_authorizer(lambda action, *args: sqlite3.SQLITE_DENY
                            if action == sqlite3.SQLITE_ALTER_TABLE else sqlite3.SQLITE_OK)
        with pytest.raises(sqlite3.DatabaseError, match="authorized"):
            lifecycle._native.migrate_graph(conn)
        assert not conn.in_transaction and conn.execute("PRAGMA synchronous").fetchone() == (1,)
        assert conn.execute("SELECT count(*) FROM entities").fetchone() == (2,)
        assert len(list(tmp_path.glob("*.bak"))) == 1
        del cache


def test_wiki_snapshot_matches_python_order_numbers_and_visibility(graph, tmp_path, monkeypatch):
    from mnemosyne.graph.lifecycle_wiki import read_current_wiki, rebuild_wiki

    wiki = tmp_path / "위키"
    assert lifecycle._native.LIFECYCLE_WIKI_FORMAT == 1
    graph.add_entity(Entity("a", "task", "시작", {
        "z": [1e-7, 1e16, 10**32, {"z": True, "a": None}], "a": "한글\n인용",
    }, "", ""))
    graph.add_entity(Entity("b", "task", "끝", {}, "", ""))
    graph.add_entity(Entity("hidden", "task", "isolated", {}, "", ""), source_channel="work-slack")
    graph.add_relation(Relation("ab", "a", "b", "next", {"z": 1, "a": 2}, ""))
    graph.add_relation(Relation("secret", "a", "hidden", "private", {}, ""))
    result = rebuild_wiki(graph, wiki)
    text = read_current_wiki(graph, wiki)
    assert "isolated" not in text and "private" not in text
    assert result["entities"] == 2 and result["relations"] == 1
    with monkeypatch.context() as fallback:
        fallback.setattr(lifecycle, "_native", None)
        assert rebuild_wiki(graph, wiki) == result
        assert read_current_wiki(graph, wiki) == text
    graph.conn.execute("UPDATE entities SET properties='bad json' WHERE id='a'")
    graph.conn.commit()
    with pytest.raises(LifecycleError, match="wiki JSON"):
        rebuild_wiki(graph, wiki)
    assert LifecycleStore(graph).status()["wiki_dirty"]
    assert (wiki / "index.md").read_text(encoding="utf-8") == text


def approval(graph, value):
    return {
        "action": "approve", "actor": "owner", "approval_id": "approved",
        "expected_generation": LifecycleStore(graph).status()["generation"],
        "change": {
            "action": "correct", "target_kind": "entity", "target_id": "project",
            "scope_id": None, "property": "status", "value": value,
            "effective_scope": {"kind": "claim"},
        },
    }


def execute(job="execution"):
    return {"action": "execute", "actor": "owner", "approval_id": "approved", "job_id": job}


@pytest.mark.parametrize("native_first", [False, True])
def test_reopen_cross_engine_hashes_and_approval(tmp_path, monkeypatch, native_first):
    path = str(tmp_path / "mixed.db")
    native = lifecycle._native
    assert native is not None
    values = [1e-7, 10**32, "교정", {"z": 1.0, "a": False}]
    evidence = [entity(status="pending", metrics=values)]
    monkeypatch.setattr(lifecycle, "_native", native if native_first else None)
    with closing(KnowledgeGraph(path)) as kg:
        observe(kg, token())
        applied = replace(kg, token(), evidence)
        request = approval(kg, values)
        LifecycleStore(kg).apply(request)
    monkeypatch.setattr(lifecycle, "_native", None if native_first else native)
    with closing(KnowledgeGraph(path)) as kg:
        store = LifecycleStore(kg)
        assert replace(kg, token(), evidence)["applied_generation"] == applied["generation"]
        assert replace(kg, token(), evidence, job_id="new-job")["status"] == "duplicate"
        assert store.apply(request)["status"] == "duplicate"
        result = store.apply(execute())
        assert kg.get_entity("project").properties["metrics"] == values
        assert kg.get_entity("project").properties["status"] == values
    monkeypatch.setattr(lifecycle, "_native", native if native_first else None)
    with closing(KnowledgeGraph(path)) as kg:
        assert LifecycleStore(kg).apply(execute())["record_id"] == result["record_id"]
        assert kg.get_entity("project").properties["status"] == values


def test_failed_job_does_not_consume_approval_or_publish_history(graph):
    store = LifecycleStore(graph)
    graph.add_entity(Entity("project", "project", "project", {"status": "old"}, "", ""))
    store.apply(approval(graph, "new"))
    before = store.status()
    mode = graph.conn.execute("PRAGMA synchronous").fetchone()[0]
    graph.conn.execute("""CREATE TEMP TRIGGER fail_completion BEFORE INSERT ON lifecycle_jobs
                          BEGIN SELECT RAISE(ABORT, 'completion failed'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="completion failed"):
        store.apply(execute())
    assert not graph.conn.in_transaction
    assert graph.conn.execute("PRAGMA synchronous").fetchone()[0] == mode
    assert graph.conn.execute("SELECT writing FROM lifecycle_state").fetchone()[0] == 0
    assert store.status() == before
    assert graph.get_entity("project").properties == {"status": "old"}
    assert graph.nx_graph.nodes["project"]["properties"] == {"status": "old"}
    assert len(graph.get_entity_history("project")) == 1
    for table in ("lifecycle_legacy", "lifecycle_managed", "lifecycle_changes", "lifecycle_reviews", "lifecycle_jobs"):
        assert graph.conn.execute(f"SELECT 1 FROM {table}").fetchone() is None
    graph.conn.execute("DROP TRIGGER fail_completion")
    assert store.apply(execute())["status"] == "applied"
    assert graph.get_entity("project").properties["status"] == "new"
    assert len(graph.get_entity_history("project")) == 2


def test_skipped_approval_consumption_cannot_publish_a_change(graph):
    graph.add_entity(Entity("project", "project", "project", {}, "", ""))
    store = LifecycleStore(graph)
    store.apply(approval(graph, "new"))
    graph.conn.execute("""CREATE TEMP TRIGGER skip_consumption BEFORE UPDATE ON lifecycle_approvals
                          BEGIN SELECT RAISE(IGNORE); END""")
    with pytest.raises(LifecycleError, match="not applied"):
        store.apply(execute())
    assert graph.get_entity("project").properties == {}
    assert graph.conn.execute("SELECT 1 FROM lifecycle_changes").fetchone() is None
    graph.conn.execute("DROP TRIGGER skip_consumption")
    assert store.apply(execute())["status"] == "applied"


def test_two_sqlite_writers_cannot_consume_one_approval_twice(graph):
    graph.add_entity(Entity("project", "project", "project", {}, "", ""))
    LifecycleStore(graph).apply(approval(graph, "accepted"))
    start = Barrier(2)

    def attempt(job):
        # Bypass the Python per-path lock to exercise SQLite writer serialization.
        with closing(sqlite3.connect(graph.db_path)) as conn:
            install_sqlite_driver(conn)
            conn.row_factory = sqlite3.Row
            start.wait(timeout=5)
            try:
                return json.loads(lifecycle_apply(conn, lifecycle._json(execute(job))))["status"]
            except ValueError as exc:
                return str(exc)

    with ThreadPoolExecutor(max_workers=2) as pool:
        outcomes = list(pool.map(attempt, ["first", "second"]))
    assert sorted(outcomes) == ["applied", "approval consumed or stale"]
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_jobs").fetchone()[0] == 1
    assert graph.get_entity("project").properties["status"] == "accepted"


def test_graph_write_rollback_and_caller_transaction_ownership(graph):
    record = Entity("project", "project", "name", {}, "", "")
    graph.conn.execute("BEGIN")
    graph.conn.execute("UPDATE lifecycle_state SET generation=77")
    with pytest.raises(LifecycleError, match="existing transaction"):
        graph.add_entity(record)
    with pytest.raises(LifecycleError, match="existing transaction"):
        observe(graph, token())
    assert graph.conn.in_transaction and LifecycleStore(graph).status()["generation"] == 77
    graph.conn.rollback()
    graph.conn.execute("""CREATE TEMP TRIGGER fail_history BEFORE INSERT ON entity_history
                          BEGIN SELECT RAISE(ABORT, 'history failed'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="history failed"):
        graph.add_entity(record)
    assert not graph.conn.in_transaction
    assert not record.created_at and graph.get_entity(record.id) is None
    assert record.id not in graph.nx_graph
    graph.conn.execute("DROP TRIGGER fail_history")
    graph.add_entity(record)
    assert graph.get_entity(record.id).version == 1


def test_busy_writer_releases_gate_and_preserves_sync_policy(graph):
    graph.conn.execute("PRAGMA busy_timeout=0")
    with closing(sqlite3.connect(graph.db_path)) as other:
        other.execute("BEGIN IMMEDIATE")
        with pytest.raises(sqlite3.OperationalError, match="locked"):
            observe(graph, token())
        assert not graph.conn.in_transaction
        assert graph.conn.execute("PRAGMA synchronous").fetchone()[0] == 1
        assert graph.conn.execute("SELECT writing FROM lifecycle_state").fetchone()[0] == 0
        other.rollback()
    assert observe(graph, token())["status"] == "observed"


def test_cached_statements_respect_new_triggers_and_release_file(tmp_path):
    path = tmp_path / "cached.db"
    with closing(KnowledgeGraph(str(path))) as kg:
        record = kg.add_entity(Entity("cached", "project", "before", {}, "", ""))
        kg.update_entity(record)
        kg.conn.execute("""CREATE TEMP TRIGGER reject_cached_update BEFORE UPDATE ON entities
                           BEGIN SELECT RAISE(ABORT, 'reject update'); END""")
        record.name = "after"
        with pytest.raises(sqlite3.IntegrityError, match="reject update"):
            kg.update_entity(record)
        assert kg.get_entity("cached").name == "before"
        assert record.version == 2 and len(kg.get_entity_history("cached")) == 2
        kg.conn.execute("DROP TRIGGER reject_cached_update")
        kg.update_entity(record)
    moved = path.rename(tmp_path / "reopened.db")
    with closing(KnowledgeGraph(str(moved))) as kg:
        assert kg.get_entity("cached").name == "after"
        assert kg.get_entity("cached").version == 3


def test_driver_obeys_authorizer_and_cannot_be_invoked_by_sql(graph):
    with pytest.raises(sqlite3.OperationalError, match="not authorized"):
        graph.conn.execute("SELECT load_extension('not-allowed')")
    with pytest.raises(sqlite3.Error):
        graph.conn.execute("SELECT mnemosyne_dispatch()")

    def authorize(op, table, *_):
        if op == sqlite3.SQLITE_INSERT and table == "entity_history":
            return sqlite3.SQLITE_DENY
        return sqlite3.SQLITE_OK

    graph.conn.set_authorizer(authorize)
    record = Entity("secure", "project", "name", {}, "", "")
    with pytest.raises(sqlite3.DatabaseError, match="not authorized"):
        graph.add_entity(record)
    assert graph.get_entity("secure") is None
    assert not graph.conn.in_transaction
    graph.conn.set_authorizer(None)
    graph.add_entity(record)
    assert graph.get_entity("secure").name == "name"


def test_driver_cannot_redirect_a_write_from_a_trace_callback(graph):
    with closing(KnowledgeGraph(":memory:")) as other:
        def trace(sql):
            if "mnemosyne_dispatch" in sql:
                try:
                    other.conn.execute("SELECT mnemosyne_dispatch()")
                except sqlite3.Error:
                    pass

        graph.conn.set_trace_callback(trace)
        graph.add_entity(Entity("local", "project", "here", {}, "", ""))
        graph.conn.set_trace_callback(None)
        assert other.get_entity("local") is None
        assert graph.get_entity("local").name == "here"
        observe(other, token())
        replace(other, token(), [entity(status="memory")])
        assert other.get_entity("project").properties["status"] == "memory"


def test_native_work_without_networkx_then_incremental_visibility(graph, monkeypatch):
    with monkeypatch.context() as patch:
        patch.setitem(sys.modules, "networkx", None)
        source(graph, token(), [entity(), entity("task")], [relation()])
        source(graph, token("other"), [entity("unrelated")])
        assert graph.query("path:project,task")["path"] == ["project", "task"]
        assert graph.get_stats()["entities"] == 3
        assert graph.conn.execute(
            "SELECT 1 FROM sqlite_temp_master WHERE name='lifecycle_projection_delta'"
        ).fetchone() is None

    view = graph.nx_graph
    assert view.has_edge("project", "task")
    hidden = change(graph, "exclude")
    assert "project" not in view and "unrelated" in view
    change(graph, "restore", record_id=hidden["record_id"])
    assert view.has_edge("project", "task")
    assert graph.nx_graph is view


def full_refresh(graph):
    return graph.conn.execute(
        "SELECT 1 FROM temp.lifecycle_projection_delta WHERE kind='full'"
    ).fetchone() is not None


def test_adaptive_boundary_counts_relations_and_removals(graph):
    assert not graph.nx_graph
    nodes = [entity(), *(entity(f"n{i}") for i in range(4))]
    edges = [relation(f"e{i}", target=f"n{i}") for i in range(4)]
    source(graph, token("cold"), [entity("cold")])
    source(graph, token(), nodes, edges)
    assert full_refresh(graph)  # Five entities + four relations out of ten targets.
    hidden = change(graph, "exclude")
    assert not full_refresh(graph)
    assert not graph.nx_graph.edges

    source(graph, token(revision=2), nodes, edges)
    assert full_refresh(graph)
    assert "project" not in graph.nx_graph
    change(graph, "restore", record_id=hidden["record_id"])
    assert not full_refresh(graph)
    assert set(graph.nx_graph.edges) == {("project", f"n{i}") for i in range(4)}

    source(graph, token(revision=3), [])
    assert full_refresh(graph)
    assert set(graph.nx_graph) == {"cold"}
    source(graph, token("cold", 2), [entity("cold", status="changed")])
    assert not full_refresh(graph)
    assert graph.nx_graph.nodes["cold"]["properties"]["status"] == "changed"


def test_adaptive_full_preserves_other_claims_reviews_and_embeddings(graph):
    assert not graph.nx_graph
    hot = [entity(f"h{i}") for i in range(9)]
    source(graph, token("a"), [entity(status=1)])
    source(graph, token("b"), [entity(status=2)])
    source(graph, token("hot"), hot)
    before = graph.get_entity_history("project")
    graph.conn.execute("CREATE TABLE embeddings(entity_id TEXT PRIMARY KEY, vector BLOB)")
    graph.conn.executemany("INSERT INTO embeddings VALUES (?,x'01')", [("project",), ("h0",)])
    graph.conn.commit()
    observe(graph, token("a", 2))
    assert source(graph, token("hot", 2), hot)["status"] == "review"
    assert full_refresh(graph)
    assert graph.get_entity_history("project") == before
    assert [r[0] for r in graph.conn.execute("SELECT entity_id FROM embeddings")] == ["project"]
    assert dict(graph.conn.execute("SELECT source_id,state FROM lifecycle_sources")) == {
        "a": "pending", "b": "review", "hot": "applied",
    }
    assert replace(graph, token("a", 2), [entity(status=2)])["status"] == "applied"
    assert not full_refresh(graph)
    assert not graph.nx_graph.nodes["project"]["properties"]["review_required"]


def test_adaptive_below_threshold_includes_unmanaged_rows_and_rolls_back(graph):
    assert not graph.nx_graph
    source(graph, token(), [entity(f"h{i}") for i in range(8)])
    for name in ("left", "right"):
        graph.add_entity(Entity(name, "project", name, {}, "", ""))
    source(graph, token(revision=2), [entity(f"h{i}") for i in range(8)])
    assert not full_refresh(graph)
    t = token(revision=3)
    observe(graph, t)
    graph.conn.execute("""CREATE TEMP TRIGGER abort_job BEFORE INSERT ON lifecycle_jobs
                          BEGIN SELECT RAISE(ABORT, 'interrupted'); END""")
    nodes = [entity(f"h{i}") for i in range(10)]
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        replace(graph, t, nodes)
    assert not full_refresh(graph)
    assert "h9" not in graph.nx_graph and graph.get_entity("h9") is None
    graph.conn.execute("DROP TRIGGER abort_job")
    replace(graph, t, nodes)
    assert full_refresh(graph)
    assert set(graph.nx_graph) == {"left", "right", *(node["id"] for node in nodes)}


def test_incremental_review_is_global_but_does_not_rewrite_unrelated_claims(graph):
    source(graph, token("one"), [entity(status=1), entity("task", status=1)])
    source(graph, token("two"), [entity(status=2), entity("task", status=2)])
    before = graph.get_entity_history("task")
    graph.conn.execute("CREATE TABLE embeddings(entity_id TEXT PRIMARY KEY, vector BLOB)")
    graph.conn.executemany("INSERT INTO embeddings VALUES (?,x'01')", [("task",), ("project",)])
    graph.conn.commit()

    # Removing one conflict cannot clear a second one for the same sources.
    change(graph, "archive")
    assert graph.get_entity_history("task") == before
    assert [r[0] for r in graph.conn.execute("SELECT entity_id FROM embeddings")] == ["task"]
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_sources WHERE state='review'").fetchone()[0] == 2
    observe(graph, token("unrelated"))
    assert replace(graph, token("unrelated"), [entity("other")])["status"] == "review"
    change(graph, "exclude", identity="task")
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_sources WHERE state='review'").fetchone()[0] == 0


def test_shared_endpoint_loses_last_visible_source_then_recovers_legacy_edges(graph):
    source(graph, token("a"), [entity()])
    source(graph, token("b"), [entity()])
    source(graph, token("neighbors"), [entity("left"), entity("right")])
    graph.add_relation(Relation("in", "left", "project", "uses", {}, ""))
    graph.add_relation(Relation("out", "project", "right", "uses", {}, ""))
    assert graph.nx_graph.has_edge("left", "project")
    hidden = change(graph, "archive", "a", kind="source")
    source(graph, token("b", 2), [entity(status="current")])
    assert graph.nx_graph.nodes["project"]["properties"]["status"] == "current"
    assert graph.query("path:left,right")["path"] == ["left", "project", "right"]

    # The archived source still has active evidence, but cannot keep the endpoint visible.
    source(graph, token("b", 3), [])
    assert "project" not in graph.nx_graph
    assert not graph.conn.execute("SELECT id FROM relations").fetchall()
    change(graph, "restore", "a", kind="source", record_id=hidden["record_id"])
    assert set(graph.nx_graph.edges) == {("left", "project"), ("project", "right")}
    assert graph.get_relation("out").relation_type == "uses"


def test_projection_preserves_target_order_and_source_precedence(graph):
    # Neither input order nor SQLite's scan order decides which source wins.
    nodes = [entity("task"), entity(status="later")]
    source(graph, token("z"), nodes, [relation()])
    history = graph.conn.execute("SELECT entity_id FROM entity_history ORDER BY id")
    assert [row[0] for row in history] == ["project", "task"]

    source(graph, token("a"), [entity("task"), entity(status="first")], [relation()])
    props = graph.get_entity("project").properties
    assert props["status"] == "first" and props["review_required"]
    assert [(v["source_id"], v["location"]) for v in props["evidence"]] == [
        ("a", "app://a"), ("z", "app://z"),
    ]
    assert graph.get_relation("depends").properties["source_files"] == ["app://a", "app://z"]
    source(graph, token("a", 2), [entity(status="later"), entity("task")], [relation()])
    props = graph.get_entity("project").properties
    assert not props["review_required"]
    assert [v["revision"] for v in props["evidence"]] == [2, 1]


def test_bulk_relations_restore_indexes_on_failure_and_preserve_custom_index(graph):
    conn = graph.conn
    t = token()
    observe(graph, t)
    nodes = [entity(), entity("task")]
    edges = [relation(f"edge-{i}") for i in range(1100)]
    conn.executescript("""
        CREATE TEMP TRIGGER stop_insert BEFORE INSERT ON relations WHEN NEW.id='edge-999'
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;
    """)
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        replace(graph, t, nodes, edges)
    assert not conn.execute("SELECT 1 FROM relations").fetchone()
    assert not conn.execute("SELECT 1 FROM lifecycle_evidence").fetchone()
    assert conn.execute("SELECT count(*) FROM relations INDEXED BY idx_relations_target").fetchone()[0] == 0
    conn.executescript("""
        DROP TRIGGER stop_insert;
        DROP INDEX idx_relations_target;
        CREATE INDEX idx_relations_target ON relations(target_id, relation_type);
    """)
    replace(graph, t, nodes, edges)
    assert [r[2] for r in conn.execute("PRAGMA index_info(idx_relations_target)")] == [
        "target_id", "relation_type",
    ]
    assert conn.execute(
        "SELECT count(*) FROM relations INDEXED BY lifecycle_project_pair WHERE source_id=? AND target_id=?",
        ("project", "task"),
    ).fetchone()[0] == len(edges)
    assert conn.execute("PRAGMA integrity_check").fetchone()[0] == "ok"


def test_active_source_suffix_collision_never_retires_another_source(graph):
    left, right = "left:0123456789ab", "right:0123456789ab"
    source(graph, token(left), [entity("left-node")])
    source(graph, token(right), [entity("right-node")])
    source(graph, token(left, 2), [entity("replacement")])
    assert graph.get_entity("left-node") is None
    assert graph.get_entity("right-node").properties["evidence"][0]["source_id"] == right
    hidden = change(graph, "exclude", left, kind="source")
    assert graph.get_entity("replacement") is None
    assert graph.get_entity("right-node") is not None
    change(graph, "restore", left, kind="source", record_id=hidden["record_id"])
    assert graph.get_entity("replacement") is not None
    deleted = token(left, 3, "deleted")
    observe(graph, deleted)
    LifecycleStore(graph).apply({
        "action": "delete", **deleted, "job_id": "delete-left", "checkpoint": {},
        "deletion": {"kind": "explicit"},
    })
    assert graph.get_entity("replacement") is None
    assert graph.get_entity("right-node").properties["evidence"][0]["source_id"] == right


@pytest.mark.parametrize(("size", "edits"), [(30, 8), (1100, 14)])
@pytest.mark.parametrize("policy", [None, "automerge", "pgsz"])
def test_incremental_entity_merges_keep_fts_searchable_and_respect_policy(graph, policy, size, edits):
    conn = graph.conn
    if not conn.execute("SELECT 1 FROM sqlite_master WHERE name='entity_fts'").fetchone():
        pytest.skip("SQLite without FTS5")
    if policy:
        conn.execute(
            "INSERT INTO entity_fts(entity_fts,rank) VALUES(?,?)",
            (policy, 0 if policy == "automerge" else 3072),
        )
        if policy == "automerge":
            # Multiple initial batches plus the edits can trigger an independent crisis merge.
            conn.execute("INSERT INTO entity_fts(entity_fts,rank) VALUES('crisismerge',64)")
        conn.commit()
        settings = dict(conn.execute("SELECT k,v FROM entity_fts_config"))
    source(graph, token("base"), [entity(f"base{i}") for i in range(size)])
    for i in range(edits):
        source(graph, token(f"edit{i}"), [entity(f"item{i}", status="findme")])
    segments = conn.execute("SELECT count(DISTINCT segid) FROM entity_fts_idx").fetchone()[0]
    if policy:
        assert dict(conn.execute("SELECT k,v FROM entity_fts_config")) == settings
    if policy == "automerge":
        assert segments >= edits
    else:
        assert segments < edits
    assert conn.execute("SELECT count(*) FROM entity_fts WHERE entity_fts MATCH 'base*'").fetchone()[0] == size
    source(graph, token("edit2", 2), [entity("item2", status="newtoken")])
    assert conn.execute("SELECT count(*) FROM entity_fts WHERE entity_fts MATCH 'findme'").fetchone()[0] == edits - 1
    assert conn.execute("SELECT name FROM entity_fts WHERE entity_fts MATCH 'newtoken'").fetchone()[0] == "item2"
    conn.execute("INSERT INTO entity_fts(entity_fts,rank) VALUES('integrity-check',1)")
    conn.rollback()


def test_existing_fts_run_survives_repeated_replacements(graph):
    conn = graph.conn
    if not conn.execute("SELECT 1 FROM sqlite_master WHERE name='entity_fts'").fetchone():
        pytest.skip("SQLite without FTS5")
    # A compacted two-batch index predates the deeper initial projection.
    source(graph, token("archive"), [entity(f"fixed{i}") for i in range(400)])
    source(graph, token("live"), [entity("changing", status="word1")])
    with conn:
        conn.execute("INSERT INTO entity_fts(entity_fts) VALUES('optimize')")
    search = "SELECT name FROM entity_fts WHERE entity_fts MATCH ?"
    for revision in range(2, 41):
        source(graph, token("live", revision), [entity("changing", status=f"word{revision}")])
        assert not conn.execute(search, (f"word{revision - 1}",)).fetchone()
        assert [row[0] for row in conn.execute(search, (f"word{revision}",))] == ["changing"]
    assert conn.execute("SELECT count(*) FROM entity_fts WHERE entity_fts MATCH 'fixed*'").fetchone()[0] == 400
    conn.execute("INSERT INTO entity_fts(entity_fts,rank) VALUES('integrity-check',1)")
    conn.rollback()


def test_relation_pair_suffix_collision_keeps_exact_edges_and_last_label(graph, monkeypatch):
    from mnemosyne_core import RelationQuery, query_relations

    from mnemosyne.retrieval.strategies.graph import GraphStrategy

    left, right = "앞:0123456789ab", "뒤:fedcba6789ab"
    nodes = [entity(), entity(left), entity(right)]
    edges = [relation("a", target=left), relation("b", target=right)]
    edges[1]["relation_type"] = "other"
    source(graph, token(), nodes, edges)
    assert graph.nx_graph["project"][left]["relation_type"] == "depends_on"
    query = RelationQuery(source="project", target=left)
    assert [edge.id for edge in query_relations(str(graph.db_path), query)] == ["a"]
    assert graph.query(f"path:project,{left}")["edges"][0]["relation"] == "depends_on"
    assert graph.query(f"path:project,{right}")["edges"][0]["relation"] == "other"
    with closing(GraphStrategy(graph.db_path)) as strategy:
        assert strategy.get_connection_strength("project", left) == 0.7
        assert strategy.get_connection_strength(right, "project") == 0.7
    for read in (graph._read_graph, None):
        monkeypatch.setattr(graph, "_read_graph", read)
        assert graph.query(f"relation:depends_on(project,{left})")["count"] == 1
        assert graph.query(f"relation:depends_on(project,{right})")["count"] == 0
    source(graph, token(revision=2), nodes, edges[1:])
    assert not graph.nx_graph.has_edge("project", left)
    assert graph.nx_graph["project"][right]["relation_type"] == "other"


def legacy_history(c):
    c.executescript("""
        DROP TABLE lifecycle_evidence;
        DROP TABLE lifecycle_jobs;
        CREATE TABLE lifecycle_evidence (
            source_id TEXT NOT NULL, revision INTEGER NOT NULL, kind TEXT NOT NULL,
            target_id TEXT NOT NULL, payload TEXT NOT NULL, active INTEGER NOT NULL,
            PRIMARY KEY(source_id,revision,kind,target_id));
        CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence(substr(CAST(target_id AS BLOB),-8)) WHERE active=1;
        CREATE TABLE lifecycle_jobs (
            job_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, result TEXT NOT NULL,
            completed_at TEXT NOT NULL) WITHOUT ROWID;
    """)


@pytest.mark.parametrize("edited", [False, True])
def test_history_rekey_after_project_indexing(graph, tmp_path, edited):
    from tests.test_rust_core_code import project, register

    c = graph.conn
    legacy_history(c)
    register(graph, tmp_path)
    path = tmp_path / "lib.py"
    path.write_bytes(b"def original(): return 1\n")
    project(graph, tmp_path)
    if edited:
        path.write_bytes(b"def renamed(): return 2\n")
        assert project(graph, tmp_path)["retired"] > 0
    rows = "SELECT rowid,* FROM lifecycle_evidence ORDER BY rowid"
    before = c.execute(rows).fetchall()
    assert lifecycle._native.migrate_graph(c)
    assert c.execute(rows).fetchall() == before
    assert project(graph, tmp_path)["parsed_files"] == 0
    path.write_bytes(b"def updated(): return 3\n")
    assert project(graph, tmp_path)["retired"] > 0
    assert not c.execute("SELECT 1 FROM entities WHERE name IN ('original','renamed')").fetchone()
    assert c.execute("SELECT 1 FROM entities WHERE name='updated'").fetchone()


V16_JOBS = """CREATE TABLE lifecycle_jobs (
    job_id TEXT NOT NULL, request_digest TEXT NOT NULL, result TEXT NOT NULL,
    completed_at TEXT NOT NULL, id_size INTEGER NOT NULL CHECK(id_size=length(job_id)),
    PRIMARY KEY(id_size,job_id)) WITHOUT ROWID"""


def v16_jobs(c):
    c.execute("DROP TABLE lifecycle_jobs")
    c.execute(V16_JOBS)
    c.executemany(
        "INSERT INTO lifecycle_jobs(job_id,request_digest,result,completed_at,id_size)"
        " VALUES (?,?,?,?,length(?1))",
        [(job, f"digest-{job}", "{}", "then") for job in ("a:9", "a:10", "a:2", "z")],
    )
    return c.execute(
        "SELECT job_id,request_digest,result,completed_at,id_size FROM lifecycle_jobs ORDER BY job_id"
    ).fetchall()


def job_columns(c):
    return [r[0] for r in c.execute("SELECT name FROM pragma_table_info('lifecycle_jobs') ORDER BY cid")]


def test_jobs_move_key_columns_first_in_one_transaction(graph):
    c = graph.conn
    before = v16_jobs(c)
    c.commit()
    assert job_columns(c)[-1] == "id_size"
    c.set_authorizer(lambda op, name, *args: sqlite3.SQLITE_DENY if (
        op == sqlite3.SQLITE_DROP_TABLE and name == "lifecycle_jobs_v16"
    ) else sqlite3.SQLITE_OK)
    try:
        with pytest.raises(sqlite3.DatabaseError, match="authorized"):
            lifecycle._native.migrate_graph(c)
    finally:
        c.set_authorizer(None)
    assert job_columns(c)[-1] == "id_size"
    assert not c.execute("SELECT 1 FROM sqlite_master WHERE name='lifecycle_jobs_v16'").fetchone()
    assert lifecycle._native.migrate_graph(c) is None  # no backup of the whole database
    assert job_columns(c)[0] == "id_size"
    assert c.execute(
        "SELECT job_id,request_digest,result,completed_at,id_size FROM lifecycle_jobs ORDER BY job_id"
    ).fetchall() == before
    assert [r[0] for r in c.execute("PRAGMA integrity_check")] == ["ok"]
    version = c.execute("PRAGMA schema_version").fetchone()[0]
    lifecycle._native.migrate_graph(c)
    assert c.execute("PRAGMA schema_version").fetchone()[0] == version
    source(graph, token(), [entity()])
    assert graph.get_entity("project").name == "project"


def test_jobs_with_dependents_keep_working_in_old_column_order(graph):
    c = graph.conn
    before = v16_jobs(c)
    c.execute("CREATE VIEW user_jobs AS SELECT job_id FROM lifecycle_jobs")
    c.commit()
    lifecycle._native.migrate_graph(c)
    assert job_columns(c)[-1] == "id_size"
    assert c.execute("SELECT count(*) FROM user_jobs").fetchone()[0] == len(before)
    source(graph, token(), [entity()])
    assert graph.get_entity("project").name == "project"


def test_history_rekey_accepts_the_jobs_table_of_released_versions(graph):
    # v0.14.0 through v0.15.1 created lifecycle_jobs as an ordinary rowid table.
    c = graph.conn
    legacy_history(c)
    c.executescript("""
        DROP TABLE lifecycle_jobs;
        CREATE TABLE lifecycle_jobs (
            job_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, result TEXT NOT NULL,
            completed_at TEXT NOT NULL);
        INSERT INTO lifecycle_jobs VALUES ('legacy','hash','{}','then');
    """)
    assert lifecycle._native.migrate_graph(c)
    assert job_columns(c)[0] == "id_size"
    assert tuple(c.execute("SELECT * FROM lifecycle_jobs").fetchone()) == (
        6, "legacy", "hash", "{}", "then",
    )
    assert [r[0] for r in c.execute("PRAGMA integrity_check")] == ["ok"]


@pytest.mark.parametrize("use_native", [True, False])
def test_without_rowid_tables_declare_key_columns_first(tmp_path, monkeypatch, use_native):
    # SQLite 3.40 reports NULLs that are not there when a NOT NULL value column
    # precedes a key column of a WITHOUT ROWID table; the check is version independent.
    monkeypatch.setattr(lifecycle, "_native", lifecycle._native if use_native else None)
    with closing(KnowledgeGraph(str(tmp_path / f"{use_native}.db"))) as kg:
        misplaced = kg.conn.execute(
            """SELECT name FROM sqlite_master m WHERE type='table' AND sql LIKE '%WITHOUT ROWID%'
               AND (SELECT max(cid)+1-count(*) FROM pragma_table_info(m.name) WHERE pk>0)!=0"""
        ).fetchall()
        assert not misplaced
        assert kg.conn.execute("SELECT count(*) FROM sqlite_master WHERE name='lifecycle_jobs'").fetchone()[0] == 1
        assert job_columns(kg.conn)[0] == "id_size"


@pytest.mark.parametrize(("temp_store", "scratch"), [
    ("DEFAULT", False), ("DEFAULT", True), ("FILE", False), ("MEMORY", False),
])
def test_history_rekey_preserves_old_writes_and_rolls_back(graph, temp_store, scratch):
    c = graph.conn
    legacy_history(c)
    c.execute(f"PRAGMA temp_store={temp_store}")
    if scratch:
        c.executescript("CREATE TEMP TABLE scratch(value); INSERT INTO scratch VALUES (23);")
    prior_store = c.execute("PRAGMA temp_store").fetchone()[0]
    # External references must prevent rebuilding the tables.
    c.execute("CREATE VIEW user_jobs AS SELECT job_id FROM lifecycle_jobs")
    lifecycle._native.migrate_graph(c)
    assert not c.execute("SELECT * FROM user_jobs").fetchall()
    c.execute("DROP VIEW user_jobs")
    with c:
        c.execute("INSERT INTO lifecycle_jobs VALUES ('legacy','hash','{}','then')")
        c.execute("INSERT INTO lifecycle_evidence VALUES ('external',1,'entity','old','{}',0)")
        payload = json.dumps({"name": "history" * 200})
        c.executemany(
            """INSERT INTO lifecycle_evidence(rowid,source_id,revision,kind,target_id,payload,active)
               VALUES (?,'external',?,'entity','previous',?,0)""",
            ((i * 10_000_000, i, payload) for i in range(1, 301)),
        )
    rows = "SELECT rowid,* FROM lifecycle_evidence ORDER BY rowid"
    before = c.execute(rows).fetchall()
    pages = c.execute("PRAGMA page_count").fetchone()[0]
    c.set_authorizer(lambda op, name, *args: sqlite3.SQLITE_DENY if (
        op == sqlite3.SQLITE_CREATE_TRIGGER and name == "lifecycle_key_insert"
    ) else sqlite3.SQLITE_OK)
    try:
        with pytest.raises(sqlite3.DatabaseError, match="authorized"):
            lifecycle._native.migrate_graph(c)
    finally:
        c.set_authorizer(None)
    assert c.execute(rows).fetchall() == before
    assert len(c.execute("SELECT * FROM lifecycle_jobs").fetchone()) == 4
    assert c.execute("PRAGMA temp_store").fetchone()[0] == prior_store
    path = lifecycle._native.migrate_graph(c)
    assert path
    assert c.execute("PRAGMA temp_store").fetchone()[0] == prior_store
    if scratch:
        assert c.execute("SELECT value FROM scratch").fetchone()[0] == 23
    with closing(sqlite3.connect(path)) as backup:
        backup.row_factory = sqlite3.Row
        assert backup.execute(rows).fetchall() == before
        assert len(backup.execute("SELECT * FROM lifecycle_jobs").fetchone()) == 4
    assert c.execute(rows).fetchall() == before
    assert tuple(c.execute("SELECT * FROM lifecycle_jobs").fetchone()) == (
        6, "legacy", "hash", "{}", "then",
    )
    # The rebuilt graph must not grow by another copy of the history payloads.
    page_size = c.execute("PRAGMA page_size").fetchone()[0]
    growth = c.execute("PRAGMA page_count").fetchone()[0] - pages
    assert growth * page_size < len(payload) * 300 // 2
    version = c.execute("PRAGMA schema_version").fetchone()[0]
    lifecycle._native.migrate_graph(c)
    assert c.execute("PRAGMA schema_version").fetchone()[0] == version
    source(graph, token(), [entity()])
    assert graph.get_entity("project").name == "project"


def test_active_target_suffix_collision_keeps_other_endpoint_visible(graph):
    left, right = "left:0123456789abcdef", "right:0123456789abcdef"
    nodes = [entity(left), entity(right), entity("task"), entity("unrelated")]
    # A relation can even share the hidden entity's full ID.
    source(graph, token(), nodes, [relation("first", left), relation("second", right), relation(left, right)])
    hidden = change(graph, "exclude", left)
    assert graph.get_relation(left).source_id == right
    assert graph.get_entity(left) is None and graph.get_relation("first") is None
    assert graph.get_entity(right).name == right
    assert graph.get_relation("second").source_id == right
    change(graph, "restore", left, record_id=hidden["record_id"])
    assert graph.get_relation("first").source_id == left
    assert graph.get_relation("second").source_id == right


def test_bulk_document_projection_preserves_escaped_provenance(graph, tmp_path):
    from mnemosyne.ingest.documents import index_documents

    path = tmp_path / "한글.md"
    text = '내용 "인용" \\ 경로'
    path.write_text("".join(f"# Chapter {i}\n{text}\n" for i in range(515)), encoding="utf-8")
    result = index_documents(graph, path)
    assert result["entities"] == 516 and result["relations"] == 515
    raw, payload, sid, location = graph.conn.execute("""
        SELECT n.properties,e.payload,s.source_id,s.location
        FROM entities n JOIN lifecycle_evidence e ON e.target_id=n.id
        JOIN lifecycle_sources s ON s.source_id=e.source_id WHERE n.name='Chapter 10'
    """).fetchone()
    item = json.loads(payload)
    assert text in item["excerpt"]
    expected = {
        **item["properties"],
        "evidence": [{"source_id": sid, "revision": 1, "location": location,
                      "locator": item["locator"], "excerpt": item["excerpt"]}],
        "source_file": location, "source_files": [location], "review_required": False,
    }
    assert raw == json.dumps(expected, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


@pytest.mark.parametrize(("old_target", "old_pair"), [
    ("(active,kind,target_id)", "target_id"),
    ("(kind,target_id) WHERE active=1", "target_id"),
    ("(kind,substr(CAST(target_id AS BLOB),-16)) WHERE active=1", "substr(CAST(target_id AS BLOB),-12)"),
    ("(substr(CAST(target_id AS BLOB),-16)) WHERE active=1", "substr(CAST(target_id AS BLOB),-12)"),
])
def test_previous_indexes_rollback_and_property_updates_preserve_history(graph, old_target, old_pair):
    source(graph, token("cold"), [entity("other")])
    source(graph, token(), [entity(status="priorword"), entity("task")], [relation(weight=1)])
    conn = graph.conn
    conn.executescript(f"""
        DROP INDEX lifecycle_evidence_active;
        CREATE INDEX lifecycle_evidence_active ON lifecycle_evidence{old_target};
        DROP INDEX lifecycle_active_source;
        CREATE INDEX lifecycle_active_source ON lifecycle_evidence(source_id) WHERE active=1;
        DROP INDEX lifecycle_project_pair;
        CREATE INDEX lifecycle_project_pair ON relations(source_id,{old_pair});
        CREATE INDEX idx_relations_source ON relations(source_id);
        CREATE TEMP TRIGGER reject_job BEFORE INSERT ON lifecycle_jobs
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;
    """)
    old_edge = graph.get_relation("depends")
    t = token(revision=2)
    observe(graph, t)
    before = conn.execute("PRAGMA schema_version").fetchone()[0]
    nodes, edges = [entity(status="currentword"), entity("task")], [relation(weight=2)]
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        replace(graph, t, nodes, edges)
    assert conn.execute("PRAGMA schema_version").fetchone()[0] == before
    assert graph.get_relation("depends").properties["weight"] == 1
    conn.execute("DROP TRIGGER reject_job")
    assert graph.nx_graph["project"]["task"]["properties"]["weight"] == 1
    replace(graph, t, nodes, edges)
    assert graph.nx_graph["project"]["task"]["properties"]["weight"] == 2
    assert conn.execute("PRAGMA schema_version").fetchone()[0] == before
    evidence = conn.execute("SELECT * FROM lifecycle_evidence ORDER BY rowid").fetchall()
    assert any(not row["active"] for row in evidence)
    target_key = "SELECT sql FROM sqlite_master WHERE name='lifecycle_evidence_active'"
    previous = conn.execute(target_key).fetchone()[0]
    assert previous.endswith(old_target)
    conn.set_authorizer(lambda action, *args: sqlite3.SQLITE_DENY
                        if action == sqlite3.SQLITE_CREATE_INDEX else sqlite3.SQLITE_OK)
    try:
        with pytest.raises(sqlite3.DatabaseError, match="authorized"):
            lifecycle._native.migrate_graph(conn)
    finally:
        conn.set_authorizer(None)
    assert conn.execute(target_key).fetchone()[0] == previous
    pair_key = "SELECT sql FROM sqlite_master WHERE name='lifecycle_project_pair'"
    assert conn.execute(pair_key).fetchone()[0].endswith(f"(source_id,{old_pair})")
    active_key = "SELECT name FROM pragma_index_info('lifecycle_active_source')"
    assert conn.execute(active_key).fetchone()[0] == "source_id"
    assert lifecycle._native.migrate_graph(conn) is None
    assert conn.execute(target_key).fetchone()[0] != previous
    plan = conn.execute("""
        EXPLAIN QUERY PLAN SELECT rowid FROM lifecycle_evidence WHERE active=1 AND target_id=?1
        AND substr(CAST(target_id AS BLOB),-8)=substr(CAST(?1 AS BLOB),-8)
    """, ("project",)).fetchall()
    assert any("lifecycle_evidence_active" in row[3] and "<expr>=?" in row[3] for row in plan)
    plan = conn.execute("""
        EXPLAIN QUERY PLAN SELECT rowid FROM relations WHERE source_id=?1 AND target_id=?2
        AND substr(CAST(target_id AS BLOB),-6)=substr(CAST(?2 AS BLOB),-6)
    """, ("project", "task")).fetchall()
    assert any("lifecycle_project_pair" in row[3] and "<expr>=?" in row[3] for row in plan)
    assert conn.execute("SELECT partial FROM pragma_index_list('lifecycle_evidence') "
                        "WHERE name='lifecycle_evidence_active'").fetchone()[0] == 1
    assert conn.execute(active_key).fetchone()[0] is None
    assert not conn.execute("SELECT 1 FROM sqlite_master WHERE name='idx_relations_source'").fetchone()
    assert conn.execute("SELECT * FROM lifecycle_evidence ORDER BY rowid").fetchall() == evidence
    edge = graph.get_relation("depends")
    assert edge.version == old_edge.version + 1 and edge.created_at == old_edge.created_at
    assert graph.query("search:currentword")["count"] == 1
    assert not graph.query("search:priorword")["count"]
    assert [row["properties"]["status"] for row in graph.get_entity_history("project")] == [
        "currentword", "priorword",
    ]
    with closing(KnowledgeGraph(str(graph.db_path))) as reopened:
        assert reopened.query("path:project,task")["path"] == ["project", "task"]
        assert reopened.conn.execute("PRAGMA integrity_check").fetchone()[0] == "ok"


def test_rewire_parallel_edges_and_recover_hidden_legacy_edges(graph):
    nodes = [entity(), entity("task"), entity("next")]
    source(graph, token(), nodes, [relation("first", weight=1), relation("second", weight=2)])
    assert graph.nx_graph["project"]["task"]["properties"]["weight"] == 2
    source(graph, token(revision=2), nodes,
           [relation("first", weight=1), relation("second", target="next", weight=3)])
    assert graph.nx_graph["project"]["task"]["properties"]["weight"] == 1
    assert graph.nx_graph["project"]["next"]["properties"]["weight"] == 3
    graph.add_relation(Relation("legacy", "next", "project", "returns", {}, ""))
    hidden = change(graph, "exclude")
    assert "project" not in graph.nx_graph and graph.get_relation("legacy") is None
    with closing(KnowledgeGraph(str(graph.db_path))) as reopened:
        change(reopened, "restore", record_id=hidden["record_id"])
        assert set(reopened.nx_graph.edges) == {
            ("project", "task"), ("project", "next"), ("next", "project")
        }
        assert reopened.get_relation("legacy").relation_type == "returns"


def test_cache_refreshes_external_and_raw_changes_without_losing_pending_moves(graph):
    source(graph, token(), [entity()])
    assert "project" in graph.nx_graph
    observe(graph, token(revision=2), location="app://moved")
    with closing(KnowledgeGraph(str(graph.db_path))) as other:
        source(other, token("external"), [entity("another")])
    source(graph, token("local"), [entity("local")])
    assert graph.nx_graph.nodes["project"]["properties"]["source_file"] == "app://moved"
    assert "another" in graph.nx_graph
    assert LifecycleStore(graph).inspect("source", "meeting-1")["source"]["state"] == "pending"

    graph.add_entity(Entity("plain", "project", "before", {}, "", ""))
    graph.conn.execute("UPDATE entities SET name='from SQL' WHERE id='plain'")
    graph.conn.commit()
    source(graph, token("local", 2), [entity("local", status="changed")])
    assert graph.nx_graph.nodes["plain"]["name"] == "from SQL"


def test_old_database_bootstraps_and_alternating_writers_retain_shared_evidence(tmp_path, monkeypatch):
    path = str(tmp_path / "upgrade.db")
    native = lifecycle._native
    monkeypatch.setattr(lifecycle, "_native", None)
    with closing(KnowledgeGraph(path)) as kg:
        source(kg, token(), [entity(status="old"), entity("gone")])
        source(kg, token("shared"), [entity(shared=True)])
    monkeypatch.setattr(lifecycle, "_native", native)
    with closing(KnowledgeGraph(path)) as kg:
        source(kg, token(revision=2), [entity(status="new")])
        assert kg.get_entity("gone") is None
        assert kg.get_entity("project").properties["shared"] is True
    monkeypatch.setattr(lifecycle, "_native", None)
    with closing(KnowledgeGraph(path)) as kg:
        source(kg, token("shared", 2), [entity(shared=False)])
    monkeypatch.setattr(lifecycle, "_native", native)
    with closing(KnowledgeGraph(path)) as kg:
        source(kg, token("third"), [entity("third")])
        assert kg.nx_graph.nodes["project"]["properties"]["shared"] is False
        assert kg.nx_graph.nodes["project"]["properties"]["status"] == "new"
        assert len(kg.get_entity_history("project")) == 4


def test_failed_projection_preserves_review_work_and_allows_retry(graph):
    source(graph, token(), [entity(status=1)])
    source(graph, token("other"), [entity(status=2)])
    t = token("other", 2)
    observe(graph, t)
    graph.conn.execute("""CREATE TEMP TRIGGER abort_publish BEFORE INSERT ON lifecycle_jobs
                          BEGIN SELECT RAISE(ABORT, 'interrupted'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        replace(graph, t, [])
    assert graph.nx_graph.nodes["project"]["properties"]["review_required"]
    graph.conn.execute("DROP TRIGGER abort_publish")
    assert replace(graph, t, [])["status"] == "applied"
    assert not graph.nx_graph.nodes["project"]["properties"]["review_required"]
    assert graph.get_entity("project").properties["status"] == 1


def test_damaged_projection_tracking_fails_before_committing_stale_answers(graph):
    source(graph, token(), [entity(status="original")])
    graph.conn.execute("DROP TRIGGER lifecycle_project_revision")
    t = token(revision=2)
    observe(graph, t)
    with pytest.raises(LifecycleError, match="incomplete projection schema"):
        replace(graph, t, [entity(status="replacement")])
    assert graph.get_entity("project").properties["status"] == "original"
    assert graph.conn.execute("SELECT applied_revision FROM lifecycle_sources").fetchone()[0] == 1


def test_damaged_gate_never_falls_back_to_unprotected_writes(graph):
    graph.conn.execute("DROP TRIGGER lifecycle_dirty_entities_update")
    with pytest.raises(LifecycleError, match="incomplete lifecycle schema"):
        observe(graph, token())
    with pytest.raises(LifecycleError, match="incomplete lifecycle schema"):
        graph.add_entity(Entity("unsafe", "project", "name", {}, "", ""))
    assert graph.conn.execute("SELECT 1 FROM lifecycle_sources").fetchone() is None
    assert graph.get_entity("unsafe") is None
