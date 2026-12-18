"""Tree-sitter wheel contracts, including scoped replay and failed replacements."""

import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import zlib
from contextlib import closing
from pathlib import Path

import pytest

from mnemosyne.extraction.deterministic.code_parser import TreeSitterExtractor
from mnemosyne.graph import KnowledgeGraph, lifecycle
from mnemosyne.ingest.documents import index_documents, index_path


@pytest.fixture
def graph(tmp_path):
    assert lifecycle._native.GRAPH_CODE_FORMAT == 1
    with closing(KnowledgeGraph(str(tmp_path / "source.db"))) as kg:
        yield kg


def test_parse_cache_keeps_scope_and_channel_separate(tmp_path):
    parser = TreeSitterExtractor()
    path = tmp_path / "example.py"
    path.write_text("import os\ndef read(): return os.getcwd()\n", encoding="utf-8")
    a, b, c = [
        parser.extract_file_full(path, scope, channel)
        for scope, channel in [("alpha", "cli"), ("beta", "cli"), ("beta", "other")]
    ]
    assert a.content_hash == b.content_hash == c.content_hash
    for result, scope, channel in ((a, "alpha", "cli"), (b, "beta", "cli"), (c, "beta", "other")):
        assert result.entities and result.imports and result.calls
        assert all(
            (item.scope_id, item.source_channel) == (scope, channel)
            for item in result.entities + result.imports + result.calls
        )


def test_python_ast_matches_reference(tmp_path, monkeypatch):
    pytest.importorskip("tree_sitter")
    pytest.importorskip("tree_sitter_python")
    source = tmp_path / "예제.py"
    source.write_text(
        '''import os, sys
import json as data
from .local import read
from typing import List, Tuple
@pkg.decorate
class Example(Base, types.Other):
    """클래스 설명"""
    @wrap(x)
    async def run(self, x: int = 0) -> str:
        def nested(y):
            return str(y) if y else ""
        if x and ok():
            return nested(os.fspath(x))
        return self.done()
print(Example())
''',
        encoding="utf-8",
    )
    native = TreeSitterExtractor().extract_file_full(source, "alpha", "test")
    monkeypatch.setattr(lifecycle, "_native", None)
    ref = TreeSitterExtractor().extract_file_full(source, "alpha", "test")
    assert ref.extraction_method == "tree-sitter"
    assert native == ref


@pytest.mark.parametrize(
    "suffix,body,dependency,caller,callee",
    [
        ("py", "from .lib import helper as h\n@wrap\ndef use(): return h()\n", ".lib", "use", "h"),
        (
            "js",
            'import {h} from "lib"; export class A { use() { return h(); } }',
            "lib",
            "use",
            "h",
        ),
        ("jsx", 'import h from "./h"; const View = () => <p>{h()}</p>;', "./h", "View", "h"),
        (
            "ts",
            'import {h} from "lib"; class A { use(): number { return h(); } }',
            "lib",
            "use",
            "h",
        ),
        (
            "tsx",
            'import h from "lib"; export const View = () => <div>{h()}</div>;',
            "lib",
            "View",
            "h",
        ),
        (
            "go",
            'package x\nimport "fmt"\ntype A struct{}\nfunc (a A) Show() { fmt.Println(1) }\n',
            "fmt",
            "Show",
            "fmt.Println",
        ),
        (
            "rs",
            'use std::{path::Path, io}; struct A; impl A { fn show(&self) { Path::new("x"); } }',
            "std::path::Path",
            "show",
            "Path::new",
        ),
    ],
)
def test_structure_includes_named_dependencies_and_call_sites(
    graph, tmp_path, suffix, body, dependency, caller, callee
):
    path = tmp_path / ("sample." + suffix)
    path.write_text(body, encoding="utf-8")
    index_documents(graph, path, code=True)
    edges = {
        tuple(row)
        for row in graph.conn.execute("""
        SELECT s.name,r.relation_type,t.name FROM relations r
        JOIN entities s ON r.source_id=s.id JOIN entities t ON r.target_id=t.id
    """)
    }
    assert (path.name, "defines", caller) in edges
    assert (path.name, "imports", dependency) in edges
    assert (caller, "calls", callee) in edges


def test_structural_index_does_not_capture_literals_or_merge_files(graph, tmp_path):
    for name in ("first", "second"):
        (tmp_path / f"{name}.py").write_text(
            '''def run(arg="hidden_default"):
    """hidden_docs"""
    return helper("hidden_arg")

def helper(value): return value
''',
            encoding="utf-8",
        )
    scope = graph.create_scope("project", "code").id
    stats = index_documents(graph, tmp_path, code=True, scope_id=scope)
    assert stats["new_files"] == 2
    assert (
        graph.conn.execute(
            "SELECT count(*) FROM entities WHERE name='run' AND scope_id=?", (scope,)
        ).fetchone()[0]
        == 2
    )
    rows = graph.conn.execute("""SELECT s.properties,t.properties FROM relations r
        JOIN entities s ON r.source_id=s.id JOIN entities t ON r.target_id=t.id
        WHERE r.relation_type='calls' AND s.name='run' AND t.name='helper' AND t.type='function' """).fetchall()
    assert len(rows) == 2
    assert all(
        json.loads(s)["evidence"][0]["source_id"] == json.loads(t)["evidence"][0]["source_id"]
        for s, t in rows
    )
    assert not graph.conn.execute(
        "SELECT 1 FROM lifecycle_evidence WHERE instr(payload,'hidden_')"
    ).fetchone()
    with pytest.raises(ValueError, match="scope"):
        index_documents(graph, tmp_path, code=True)


def test_code_replacement_and_failure_retry(graph, tmp_path):
    path = tmp_path / "job.py"
    path.write_bytes(b"def oldname(): return 1\n")
    stamp = path.stat()
    index_documents(graph, path, code=True)
    assert index_documents(graph, path, code=True)["unchanged"] == 1
    path.write_bytes(b"def broken(:\n")
    result = index_documents(graph, path, code=True)
    assert result["skipped"] == 1 and "syntax error" in result["skipped_files"][0]["error"]
    assert graph.query("search:oldname")["count"]
    path.write_bytes(b"def newname(): return 2\n")
    os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    graph.conn.executescript("""CREATE TRIGGER fail_job BEFORE INSERT ON lifecycle_jobs
                                BEGIN SELECT RAISE(ABORT,'failed commit'); END;""")
    with pytest.raises(sqlite3.Error, match="failed commit"):
        index_documents(graph, path, code=True)
    assert graph.query("search:oldname")["count"] and not graph.query("search:newname")["count"]
    graph.conn.execute("DROP TRIGGER fail_job")
    assert index_documents(graph, path, code=True)["changed"] == 1
    assert graph.query("search:newname")["count"] and not graph.query("search:oldname")["count"]
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_versions").fetchone()[0] == 2


def register(graph, root):
    location = str(root.resolve())
    return graph.register_project(
        hashlib.sha256(location.encode()).hexdigest(), root.name, location
    )


def project(graph, root, **kwargs):
    return index_documents(graph, root, code=True, project_graph=True, **kwargs)


def calls(graph):
    return {
        tuple(row)
        for row in graph.conn.execute("""
        SELECT s.name,t.type,t.name,m.name FROM relations r
        JOIN entities s ON s.id=r.source_id JOIN entities t ON t.id=r.target_id
        LEFT JOIN relations d ON d.target_id=t.id AND d.relation_type='defines'
        LEFT JOIN entities m ON m.id=d.source_id
        WHERE r.relation_type='calls'
        """)
    }


def test_project_aliases_cycles_provider_deletion_and_retry(graph, tmp_path):
    scope = register(graph, tmp_path)
    package = tmp_path / "pkg"
    package.mkdir()
    provider = package / "lib.py"
    provider.write_bytes(
        b'from .view import render\ndef run(arg="hidden_default"):\n    """hidden_doc"""\n    return 1\n'
    )
    (package / "worker.py").write_bytes(
        b"from .lib import run as invoke\ndef use(): return invoke()\n"
    )
    (package / "view.py").write_bytes(b"import pkg.worker as api\ndef render(): return api.use()\n")
    (tmp_path / "other.py").write_bytes(b"def run(): return 42\n")
    (tmp_path / "external.py").write_bytes(
        b"from outside import run\ndef foreign(): return run()\n"
    )
    preview = index_path(graph.db_path, tmp_path, code=True, project_graph=True, dry_run=True)
    assert not graph.conn.execute("SELECT 1 FROM lifecycle_sources").fetchone()
    assert project(graph, tmp_path, scope_id=scope) == preview
    assert preview["dependencies"] == 3 and preview["cross_file_calls"] == 2
    assert graph.query("relation:imports_symbol")["count"] == 2
    original = {
        ("use", "function", "run", "pkg/lib.py"),
        ("render", "function", "use", "pkg/worker.py"),
        ("foreign", "call_target", "run", None),
    }
    assert calls(graph) == original
    replay = project(graph, tmp_path)
    assert replay["unchanged"] == 5 and replay["parsed_files"] == 0 and replay["affected"] == []
    row = graph.conn.execute("SELECT revision,checkpoint FROM lifecycle_sources").fetchone()
    assert row[0] == 1 and "hidden_" not in row[1]
    assert "files" not in json.loads(row[1])
    cache_sql = """SELECT path,stamp,content_hash,COALESCE(NULLIF(f.facts,''),p.facts)
                   FROM lifecycle_project_files f LEFT JOIN lifecycle_project_facts p
                   USING(source_id,path) ORDER BY path"""
    cached = graph.conn.execute(cache_sql).fetchall()
    assert len(cached) == 5 and all("hidden_" not in r[3] for r in cached)
    assert not graph.conn.execute(
        "SELECT 1 FROM lifecycle_evidence WHERE instr(payload,'hidden_')"
    ).fetchone()
    stamp = provider.stat()
    provider.write_bytes(b"def broken(:\n")
    broken = project(graph, tmp_path)
    assert [f["path"] for f in broken["skipped_files"]] == [provider.relative_to(tmp_path).as_posix()]
    assert "syntax error" in broken["skipped_files"][0]["error"] and broken["changed"] == 0
    assert calls(graph) == original
    # Only the skipped file's stamp is cleared, so the next scan retries it.
    after = graph.conn.execute(cache_sql).fetchall()
    assert [tuple(r) for r in after] == [
        (r[0], None, *r[2:]) if r[0] == "pkg/lib.py" else tuple(r) for r in cached
    ]
    cached = after
    provider.write_bytes(b"def renamed(): return 2\n")
    os.utime(provider, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    graph.conn.executescript("""CREATE TRIGGER fail_project BEFORE INSERT ON lifecycle_jobs
                              BEGIN SELECT RAISE(ABORT,'project commit failed'); END""")
    with pytest.raises(sqlite3.Error, match="project commit failed"):
        project(graph, tmp_path)
    assert calls(graph) == original
    assert graph.conn.execute("SELECT revision,checkpoint FROM lifecycle_sources").fetchone() == row
    assert graph.conn.execute(cache_sql).fetchall() == cached
    graph.conn.execute("DROP TRIGGER fail_project")
    diff = project(graph, tmp_path)
    assert diff["affected"] == ["pkg/lib.py", "pkg/view.py", "pkg/worker.py"]
    assert diff["parsed_files"] == 1 and diff["changed"] == 1
    assert ("use", "call_target", "invoke", None) in calls(graph)
    assert diff["dependencies"] == 2 and diff["cross_file_calls"] == 1
    provider.unlink()
    deleted = project(graph, tmp_path)
    assert deleted["affected"] == diff["affected"]
    assert deleted["removed"] == 1 and deleted["parsed_files"] == 0
    assert graph.query("relation:depends_on")["count"] == 1
    assert not graph.query("search:renamed")["count"]
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_versions").fetchone()[0] == 3


def test_project_repeated_edits_restore_wal_policy_and_retry(graph, tmp_path):
    register(graph, tmp_path)
    path = tmp_path / "worker.py"
    path.write_bytes(b"def work(): return first()\r\n")
    project(graph, tmp_path)
    conn = graph.conn
    sync = conn.execute("PRAGMA synchronous").fetchone()[0]
    for limit, name in ((1000, "second"), (0, "third"), (3, "fourth")):
        conn.execute(f"PRAGMA wal_autocheckpoint={limit}")
        path.write_bytes(f"# 한글\r\ndef work(): return {name}()\r\n".encode())
        conn.executescript("""
            CREATE TEMP TRIGGER reject_job BEFORE INSERT ON lifecycle_jobs
            BEGIN SELECT RAISE(ABORT,'reject edit'); END;
        """)
        previous = calls(graph)
        with pytest.raises(sqlite3.IntegrityError, match="reject edit"):
            project(graph, tmp_path)
        assert calls(graph) == previous
        assert conn.execute("PRAGMA wal_autocheckpoint").fetchone()[0] == limit
        assert conn.execute("PRAGMA synchronous").fetchone()[0] == sync
        conn.execute("DROP TRIGGER reject_job")
        assert project(graph, tmp_path)["parsed_files"] == 1
        assert calls(graph) == {("work", "call_target", name, None)}
        assert conn.execute("PRAGMA wal_autocheckpoint").fetchone()[0] == limit
        assert conn.execute("PRAGMA synchronous").fetchone()[0] == sync


def test_project_can_edit_with_a_live_reader_or_checkpoint_restriction(graph, tmp_path):
    register(graph, tmp_path)
    path = tmp_path / "worker.py"
    path.write_bytes(b"def f(): return 0\ndef g(): pass\n")
    project(graph, tmp_path)
    conn = graph.conn
    with closing(conn.execute("SELECT name FROM entities")) as cursor:
        assert cursor.fetchone()
        assert project(graph, tmp_path)["parsed_files"] == 0
        path.write_bytes(b"def f(): return 1\ndef g(): pass\n")
        assert project(graph, tmp_path)["parsed_files"] == 1
        assert cursor.fetchone()

    def deny_checkpoint(action, name, *_):
        if action == sqlite3.SQLITE_PRAGMA and name == "wal_checkpoint":
            return sqlite3.SQLITE_DENY
        return sqlite3.SQLITE_OK

    conn.set_authorizer(deny_checkpoint)
    try:
        path.write_bytes(b"def renamed(): pass\n")
        assert project(graph, tmp_path)["parsed_files"] == 1
    finally:
        conn.set_authorizer(None)
    assert graph.query("search:renamed")["count"] == 1


@pytest.mark.skipif(sqlite3.sqlite_version_info < (3, 51), reason="requires a read-only WAL probe")
@pytest.mark.parametrize("padding_pages", [3900, 4200])
def test_project_checkpoint_overlaps_only_real_edits_with_default_policy(
    graph, tmp_path, padding_pages
):
    register(graph, tmp_path)
    path = tmp_path / "worker.py"
    path.write_bytes(b"def f(): return 0\n")
    project(graph, tmp_path)
    conn = graph.conn

    def wal():
        return tuple(conn.execute("PRAGMA main.wal_checkpoint(NOOP)").fetchone())

    # An existing WAL can already be over the automatic threshold when the policy changes.
    conn.executescript("""
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE padding(data BLOB);
        PRAGMA wal_checkpoint(TRUNCATE);
    """)
    size = conn.execute("PRAGMA page_size").fetchone()[0]
    with conn:
        conn.execute("INSERT INTO padding VALUES(zeroblob(?))", (padding_pages * size,))
    path.write_bytes(b"def f(): return 1\n")
    assert project(graph, tmp_path)["parsed_files"] == 1
    busy, pages, copied = wal()
    assert busy == copied == 0 and pages >= padding_pages

    conn.execute("PRAGMA wal_autocheckpoint=1000")
    assert project(graph, tmp_path)["parsed_files"] == 0
    path.write_bytes(b"def f(): return 2\n")
    assert project(graph, tmp_path, dry_run=True)["parsed_files"] == 1
    assert wal() == (0, pages, 0)
    assert project(graph, tmp_path)["parsed_files"] == 1
    assert wal()[1] < pages
    assert conn.execute("SELECT length(data) FROM padding").fetchone()[0] == padding_pages * size
    assert conn.execute("PRAGMA wal_autocheckpoint").fetchone()[0] == 1000


@pytest.mark.skipif(sqlite3.sqlite_version_info < (3, 51), reason="requires a read-only WAL probe")
def test_watcher_backfills_after_queued_edits_without_another_save(graph, tmp_path):
    root = tmp_path / "workspace"
    root.mkdir()
    register(graph, root)
    path = root / "worker.py"
    path.write_bytes(b"def work(): pass\n")
    project(graph, root)
    conn = graph.conn
    conn.executescript("""
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE padding(data BLOB);
        PRAGMA wal_checkpoint(TRUNCATE);
    """)
    size = conn.execute("PRAGMA page_size").fetchone()[0]
    with conn:
        conn.execute("INSERT INTO padding VALUES(zeroblob(?))", (3800 * size,))

    class Finished(Exception):
        pass

    delivered = []

    def emit(line):
        event = json.loads(line)
        assert event["event"] != "error", event
        _, pages, copied = conn.execute("PRAGMA wal_checkpoint(NOOP)").fetchone()
        if event["event"] == "ready":
            assert pages < 3840
            conn.execute("PRAGMA wal_autocheckpoint=1000")
            path.write_bytes(b"".join(f"def work{i}(): pass\n".encode() for i in range(12)))
        elif event["reason"] == "change":
            assert pages >= 3840 and copied == 0
            assert conn.execute("PRAGMA wal_autocheckpoint").fetchone()[0] == 1000
            delivered.append(pages)
            if len(delivered) == 1:
                assert pages < 4096
                path.write_bytes(path.read_bytes() + b"def queued(): pass\n")
        else:
            assert event["reason"] == "periodic" and not event["stats"]["parsed_files"]
            assert len(delivered) == 2 and delivered[0] < delivered[1] == pages == copied
            raise Finished

    with pytest.raises(Finished):
        lifecycle._native.watch_project(
            conn, root, graph.db_path, None, "cli", [], 25, 1, emit
        )


@pytest.mark.parametrize("damage", [b"bad", b"bad" * 16384], ids=["small", "large"])
def test_watch_large_file_checks_damaged_parse_only_on_content_change(graph, tmp_path, damage):
    root = tmp_path / "workspace"
    root.mkdir()
    register(graph, root)
    path = root / "lib.py"
    source = b"#" + b"x" * (192 * 1024) + b"\n"
    source += b"".join(f"def f{i}(): pass\n".encode() for i in range(80))
    path.write_bytes(source)
    (root / "use.py").write_bytes(b"from lib import f0\ndef use(): f0()\n")
    project(graph, root)
    conn = graph.conn
    with conn:
        conn.execute("UPDATE lifecycle_project_facts SET facts=? WHERE path='lib.py'", (damage,))

    class Finished(Exception):
        pass

    resaved = False

    def emit(line):
        nonlocal resaved
        event = json.loads(line)
        assert event["event"] != "error", event
        stats = event["stats"]
        if event["event"] == "ready":
            assert stats["unchanged"] == 2
            path.write_bytes(source)
        elif not resaved:
            assert event["mode"] == "paths" and stats["parsed_files"] == 0
            assert calls(graph) == {("use", "function", "f0", "lib.py")}
            resaved = True
            path.write_bytes(source.replace(b"def f0(", b"def renamed("))
        else:
            assert event["reason"] == "change" and stats["parsed_files"] == 2
            assert calls(graph) == {("use", "call_target", "f0", None)}
            raise Finished

    with pytest.raises(Finished):
        lifecycle._native.watch_project(conn, root, graph.db_path, None, "cli", [], 25, 2, emit)


def test_project_job_collision_rolls_back_delta_and_allows_retry(graph, tmp_path):
    root = tmp_path / "repo"
    root.mkdir()
    register(graph, root)
    path = root / "work.py"
    path.write_bytes(b"def previous(): pass\n")
    project(graph, root)
    conn = graph.conn
    generation = conn.execute("SELECT generation FROM lifecycle_state").fetchone()[0]
    clone = tmp_path / "copy.db"
    with closing(sqlite3.connect(clone)) as copy:
        conn.backup(copy)
    path.write_bytes(b"def replacement(): pass\n")
    index_path(clone, root, code=True, project_graph=True)
    with closing(sqlite3.connect(clone)) as copy:
        job = copy.execute(
            "SELECT job_id,request_digest,result,completed_at,id_size FROM lifecycle_jobs"
            " WHERE job_id LIKE '%:2'"
        ).fetchone()

    for digest, error in [(job[1], "job already exists"), ("different", "job_id reused")]:
        with conn:
            conn.execute(
                "INSERT INTO lifecycle_jobs(job_id,request_digest,result,completed_at,id_size)"
                " VALUES (?,?,?,?,?)", (job[0], digest, *job[2:]),
            )
        with pytest.raises(ValueError, match=error):
            project(graph, root)
        assert tuple(conn.execute("SELECT generation,writing FROM lifecycle_state").fetchone()) == (
            generation, 0,
        )
        assert conn.execute("SELECT revision FROM lifecycle_sources").fetchone()[0] == 1
        assert not conn.execute("SELECT 1 FROM lifecycle_versions WHERE revision=2").fetchone()
        assert graph.query("search:previous")["count"] and not graph.query("search:replacement")["count"]
        with conn:
            conn.execute("DELETE FROM lifecycle_jobs WHERE job_id=?", (job[0],))

    assert project(graph, root)["changed"] == 1
    token, state, observed, applied = conn.execute(
        "SELECT token,state,observed_at,applied_at FROM lifecycle_versions WHERE revision=2"
    ).fetchone()
    assert state == "applied" and observed <= applied and json.loads(token)["retired"]
    saved = conn.execute(
        "SELECT request_digest,result FROM lifecycle_jobs WHERE job_id=?", (job[0],)
    ).fetchone()
    assert tuple(saved) == job[1:3]
    assert json.loads(saved[1])["generation"] == generation + 2


def test_project_history_and_job_replay_keep_original_revision(graph, tmp_path, monkeypatch):
    register(graph, tmp_path)
    path = tmp_path / "example.py"
    path.write_bytes(b"def work(): return 1\n")
    project(graph, tmp_path)
    path.write_bytes(b"def work(): return 2\n")
    assert project(graph, tmp_path)["retired"] == 0
    store = lifecycle.LifecycleStore(graph)
    sid = graph.conn.execute("SELECT source_id FROM lifecycle_sources").fetchone()[0]
    snapshot = store.inspect("source", sid)
    src = snapshot["source"]
    req = {k: src[k] for k in (
        "source_id", "revision", "source_version", "content_hash", "extractor_version",
        "ontology_version", "location", "kind", "scope_id", "source_channel",
    )}
    req.update(
        action="replace", job_id=f"{sid}:2", complete=False, retired=[],
        checkpoint=json.loads(src["checkpoint"]), entities=[], relations=[],
    )
    path.write_bytes(b"def renamed(): return 3\n")
    project(graph, tmp_path)
    history = store.inspect("source", sid)
    first, body, rename = [json.loads(v["token"]) for v in history["versions"]]
    assert "retired" not in first and body["retired"] == [] and rename["retired"]
    assert body == {k: req[k] for k in (
        "revision", "source_version", "content_hash", "extractor_version", "ontology_version", "retired",
    )}
    assert rename["source_version"] == rename["content_hash"] != body["source_version"]
    expected = {
        "source_id": sid, "status": "duplicate", "entities": 0, "relations": 0,
        "applied_generation": snapshot["generation"], **store.status(),
    }
    assert store.apply(req) == expected
    monkeypatch.setattr(lifecycle, "_native", None)
    assert store.apply(req) == expected
    with graph.conn:
        graph.conn.execute("DELETE FROM lifecycle_versions WHERE revision=2")
    with pytest.raises(lifecycle.LifecycleError, match="missing project version base"):
        store.inspect("source", sid)


def test_project_stamps_forced_reads_and_same_size_rewrite(graph, tmp_path):
    register(graph, tmp_path)
    source = tmp_path / "a.py"
    source.write_bytes(b"def old(): pass\n")
    spare = tmp_path / "spare.py"
    spare.write_bytes(b"def spare(): pass\n")
    initial = project(graph, tmp_path)
    assert initial["hashed_files"] == initial["cache_writes"] == initial["fact_writes"] == 2
    assert initial["cache_reads"] == 0
    conn = graph.conn
    baseline = conn.total_changes
    replay = project(graph, tmp_path)
    assert replay["hashed_files"] == replay["cache_reads"] == replay["cache_writes"] == 0
    assert replay["fact_writes"] == 0
    assert project(graph, tmp_path, full_scan=True)["hashed_files"] == 2
    hints = [".//a.py", "a.py", "missing.py"]
    assert project(graph, tmp_path, changed_paths=hints)["hashed_files"] == 1
    assert conn.total_changes == baseline

    # A metadata-only change refreshes the stamp, never history, and only on a real run.
    stamp = spare.stat()
    os.utime(spare, ns=(stamp.st_atime_ns, stamp.st_mtime_ns - 10_000_000_000))
    preview = project(graph, tmp_path, dry_run=True)
    assert preview["hashed_files"] == 1 and preview["parsed_files"] == preview["cache_writes"] == 0
    assert conn.total_changes == baseline
    assert project(graph, tmp_path) == preview
    assert not project(graph, tmp_path)["hashed_files"]
    assert conn.execute("SELECT revision FROM lifecycle_sources").fetchone()[0] == 1

    # A partial change list must never mask an unlisted edit or deletion.
    stamp = source.stat()
    source.write_bytes(b"def new(): pass\n")
    os.utime(source, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    diff = project(graph, tmp_path, changed_paths=["spare.py"])
    assert diff["hashed_files"] == 2 and diff["changed"] == diff["cache_writes"] == 1
    assert diff["cache_reads"] == 1 and diff["affected"] == ["a.py"]
    assert graph.query("search:new")["count"] and not graph.query("search:old")["count"]
    spare.unlink()
    assert project(graph, tmp_path, changed_paths=["a.py"])["removed"] == 1
    assert not conn.execute(
        "SELECT 1 FROM lifecycle_project_files WHERE path='spare.py'"
    ).fetchone()
    for bad in ["../a.py", source]:
        with pytest.raises(ValueError, match="project-relative"):
            project(graph, tmp_path, changed_paths=[bad])
    with pytest.raises(ValueError, match="require --project-graph"):
        index_documents(graph, tmp_path, full_scan=True)
    with pytest.raises(ValueError, match="Git|git"):
        project(graph, tmp_path, git_changes=True)


def _project_checkpoint(conn):
    version, digest, checkpoint = conn.execute(
        "SELECT extractor_version,content_hash,checkpoint FROM lifecycle_sources"
    ).fetchone()
    dependencies = {
        path: json.loads(edges) if edges is not None else None
        for path, edges in conn.execute("SELECT path,dependencies FROM lifecycle_project_files")
    }
    return version, digest, json.loads(checkpoint), dependencies


@pytest.mark.parametrize("legacy_version", ["tree-sitter-project-v2", "tree-sitter-project-v3"])
def test_project_checkpoint_upgrades_only_on_committed_edit(graph, tmp_path, legacy_version):
    register(graph, tmp_path)
    provider = tmp_path / "z.py"
    provider.write_bytes(b"def right(): return 100\n")
    (tmp_path / "a.py").write_bytes(b"def left(): pass\n")
    (tmp_path / "use.py").write_bytes(
        b"from z import right\nfrom a import left\ndef use(): right(); left()\n"
    )
    stats = project(graph, tmp_path)
    assert stats["cross_file_calls"] == 2
    conn = graph.conn
    hashes = dict(
        conn.execute("SELECT path,content_hash FROM lifecycle_project_files ORDER BY path")
    )
    manifest = {"hashes": hashes, "go_module": None}
    digest = hashlib.sha256(json.dumps(manifest, separators=(",", ":")).encode()).hexdigest()
    header = _project_checkpoint(conn)[2]
    legacy = header
    if legacy_version == "tree-sitter-project-v2":
        legacy = {
            "manifest": manifest,
            "edges": [["use.py", "a.py"], ["use.py", "z.py"]],
            "cross_file_calls": stats["cross_file_calls"],
        }
        if sqlite3.sqlite_version_info >= (3, 35, 0):
            conn.execute("ALTER TABLE lifecycle_project_files DROP COLUMN dependencies")
        else:
            conn.execute("UPDATE lifecycle_project_files SET dependencies=NULL")
    conn.execute(
        """UPDATE lifecycle_sources SET extractor_version=?,checkpoint=?,
           content_hash=?,source_version=?""",
        (legacy_version, json.dumps(legacy), digest, digest),
    )
    conn.commit()

    def snapshot():
        return (
            conn.execute("SELECT * FROM lifecycle_sources").fetchone(),
            conn.execute("SELECT * FROM lifecycle_project_files ORDER BY path").fetchall(),
        )

    original = snapshot()
    replay = project(graph, tmp_path)
    assert replay["parsed_files"] == replay["cache_writes"] == replay["fact_writes"] == 0
    assert snapshot() == original
    provider.write_bytes(b"def right(): return 123\n")
    preview = project(graph, tmp_path, dry_run=True)
    assert preview["parsed_files"] == preview["cache_writes"] == 1
    if legacy_version == "tree-sitter-project-v3":
        assert preview["fact_writes"] == 0
    assert snapshot() == original
    conn.executescript("""
        CREATE TRIGGER deny_upgrade BEFORE INSERT ON lifecycle_jobs
        BEGIN SELECT RAISE(ABORT,'upgrade denied'); END;
    """)
    with pytest.raises(sqlite3.Error, match="upgrade denied"):
        project(graph, tmp_path)
    assert snapshot() == original
    conn.execute("DROP TRIGGER deny_upgrade")
    assert project(graph, tmp_path) == preview
    version, upgraded, checkpoint, edges = _project_checkpoint(conn)
    assert version == "tree-sitter-project-v4"
    # All three sorted paths fit in a single v4 leaf.
    hashes["z.py"] = hashlib.sha256(provider.read_bytes()).hexdigest()
    leaf = hashlib.sha256(b"\x00")
    for pair in hashes.items():
        leaf.update(json.dumps(pair, separators=(",", ":")).encode())
    expected = hashlib.sha256(b"\x02" + len(hashes).to_bytes(8, "big") + leaf.digest() + b"null")
    assert upgraded == expected.hexdigest()
    assert conn.execute("SELECT source_version FROM lifecycle_sources").fetchone()[0] == upgraded
    assert checkpoint == header
    assert set(checkpoint) == {"go_module", "cross_file_calls", "graph_digest"}
    assert checkpoint["cross_file_calls"] == 2
    assert edges == {"a.py": None, "use.py": ["a.py", "z.py"], "z.py": None}
    assert project(graph, tmp_path)["parsed_files"] == 0


@pytest.mark.parametrize(
    "damage",
    [
        """UPDATE lifecycle_project_files SET dependencies='["spare.py"]' WHERE path='use.py'""",
        "UPDATE lifecycle_project_files SET dependencies='[' WHERE path='use.py'",
        "DELETE FROM lifecycle_project_files WHERE path='spare.py'",
    ],
)
def test_project_checkpoint_damage_recovered_without_edits(graph, tmp_path, damage):
    register(graph, tmp_path)
    (tmp_path / "provider.py").write_bytes(b"def run(): pass\n")
    (tmp_path / "use.py").write_bytes(b"from provider import run\ndef use(): run()\n")
    (tmp_path / "spare.py").write_bytes(b"def spare(): pass\n")
    project(graph, tmp_path)
    clean = _project_checkpoint(graph.conn)
    graph.conn.execute(damage)
    graph.conn.commit()
    assert project(graph, tmp_path)["parsed_files"] == 3
    assert _project_checkpoint(graph.conn) == clean
    assert calls(graph) == {("use", "function", "run", "provider.py")}
    assert project(graph, tmp_path)["parsed_files"] == 0


def test_project_large_legacy_parse_moves_once_and_recovers(graph, tmp_path):
    register(graph, tmp_path)
    path = tmp_path / "lib.py"
    body = b"".join(f"def f{i}(): return 'hidden_text'\n".encode() for i in range(80))
    path.write_bytes(body)
    (tmp_path / "use.py").write_bytes(b"from lib import f0\ndef use(): f0()\n")
    project(graph, tmp_path)
    conn = graph.conn
    external = "SELECT facts FROM lifecycle_project_facts WHERE path='lib.py'"
    inline = "SELECT facts FROM lifecycle_project_files WHERE path='lib.py'"
    packed = conn.execute(external).fetchone()[0]
    facts = zlib.decompress(packed).decode()
    assert len(packed) < len(facts) and "hidden_text" not in facts
    assert not conn.execute(inline).fetchone()[0]
    # Recreate an inline v4 checkpoint without the side table or its triggers.
    conn.execute("UPDATE lifecycle_project_files SET facts=? WHERE path='lib.py'", (facts,))
    conn.executescript("""
        DROP TRIGGER lifecycle_facts_inline;
        DROP TRIGGER lifecycle_facts_delete;
        DROP TABLE lifecycle_project_facts;
        CREATE TRIGGER interrupt BEFORE INSERT ON lifecycle_jobs
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;
    """)
    assert project(graph, tmp_path)["parsed_files"] == 0
    path.write_bytes(body + b"# edit\n")
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        project(graph, tmp_path)
    assert conn.execute(inline).fetchone()[0] == facts
    assert not conn.execute(
        "SELECT 1 FROM sqlite_master WHERE name='lifecycle_project_facts'"
    ).fetchone()
    conn.execute("DROP TRIGGER interrupt")
    assert project(graph, tmp_path)["fact_writes"] == 0
    assert conn.execute(external).fetchone()[0] == facts
    conn.executescript("""
        CREATE TRIGGER no_rewrite BEFORE INSERT ON lifecycle_project_facts
        BEGIN SELECT RAISE(ABORT,'rewriting unchanged facts'); END;
    """)
    path.write_bytes(body)
    assert project(graph, tmp_path)["fact_writes"] == 0
    conn.executescript("""
        DROP TRIGGER no_rewrite;
        DELETE FROM lifecycle_project_facts WHERE path='lib.py';
    """)
    path.write_bytes(body + b"# recover\n")
    assert project(graph, tmp_path)["parsed_files"] == 2
    assert zlib.decompress(conn.execute(external).fetchone()[0]).decode() == facts
    for damaged in (packed[:-5], zlib.compress(b"{}")):
        conn.execute("UPDATE lifecycle_project_facts SET facts=? WHERE path='lib.py'", (damaged,))
        conn.commit()
        path.write_bytes(path.read_bytes() + b"# retry\n")
        assert project(graph, tmp_path)["parsed_files"] == 2
        assert zlib.decompress(conn.execute(external).fetchone()[0]).decode() == facts
    assert calls(graph) == {("use", "function", "f0", "lib.py")}
    path.write_bytes(b"def f0(): pass\n")
    project(graph, tmp_path)
    assert conn.execute(inline).fetchone()[0] and not conn.execute(external).fetchone()
    path.write_bytes(body)
    project(graph, tmp_path)
    path.unlink()
    assert project(graph, tmp_path)["removed"] == 1
    assert not conn.execute(external).fetchone()
    assert calls(graph) == {("use", "call_target", "f0", None)}


@pytest.mark.parametrize("count", [75, 1100])
def test_bulk_projection_respects_bind_limit_and_rolls_back_skipped_edge(graph, tmp_path, count):
    register(graph, tmp_path)
    (tmp_path / "many.py").write_bytes(
        b"".join(f"def f{i}(): pass\n".encode() for i in range(count))
    )
    conn = graph.conn
    conn.executescript("""
        CREATE TRIGGER skip_edge BEFORE INSERT ON relations
        WHEN (SELECT count(*) FROM relations)=40 BEGIN SELECT RAISE(IGNORE); END;
    """)
    # Exercise full batches and the tail even on builds with a high default variable limit.
    if hasattr(conn, "setlimit"):
        conn.setlimit(sqlite3.SQLITE_LIMIT_VARIABLE_NUMBER, 180)
    with pytest.raises(ValueError, match="incomplete lifecycle batch"):
        project(graph, tmp_path)
    for table in ("entities", "relations", "entity_history", "lifecycle_evidence", "lifecycle_jobs"):
        assert not conn.execute(f"SELECT 1 FROM {table}").fetchone()
    conn.execute("DROP TRIGGER skip_edge")
    stats = project(graph, tmp_path)
    assert stats["entities"] == count + 1 and stats["relations"] == count
    assert graph.query(f"search:f{count - 1}")["count"] == 1
    history = list(conn.execute("SELECT entity_id,properties FROM entity_history ORDER BY id"))
    assert history == list(conn.execute("SELECT id AS entity_id,properties FROM entities ORDER BY id"))
    assert len(history) == count + 1
    props = json.loads(conn.execute("SELECT properties FROM entities WHERE name='f74'").fetchone()[0])
    assert props["evidence"][0]["locator"] == "L75-L75"
    assert props["source_files"] == [props["evidence"][0]["location"]]
    assert not conn.execute("PRAGMA foreign_key_check").fetchall()

    # A complete scan hashes the module and definitions in source order,
    # even when evidence pages are laid out in hashed target order.
    claims = [
        (kind, key, json.loads(payload))
        for kind, key, payload in conn.execute("SELECT kind,target_id,payload FROM lifecycle_evidence")
    ]
    lines = {key: data["properties"].get("line_start", 0) for kind, key, data in claims if kind == "entity"}
    claims.sort(key=lambda row: (row[0], lines[row[2].get("target_id", row[1])]))
    applied = {"action": "replace", "note_text": None, "payloads": claims}
    encoded = json.dumps(applied, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    digest = conn.execute("SELECT applied_digest FROM lifecycle_sources").fetchone()[0]
    assert digest == hashlib.sha256(encoded.encode()).hexdigest()


def test_bulk_relation_annotations_match_incremental_projection(graph, tmp_path):
    register(graph, tmp_path)
    path = tmp_path / "예제.py"
    text = "from 외부 import 실행\n" + "".join(f"def f{i}(): 실행()\n" for i in range(360))
    path.write_text(text, encoding="utf-8")
    assert project(graph, tmp_path)["relations"] > 720
    conn = graph.conn
    sid, location = conn.execute("SELECT source_id,location FROM lifecycle_sources").fetchone()
    for raw, payload in conn.execute("""
        SELECT r.properties,e.payload FROM relations r JOIN lifecycle_evidence e ON e.target_id=r.id
        WHERE e.kind='relation' AND e.active=1
    """):
        expected = {
            **json.loads(payload)["properties"],
            "evidence": [{"location": location, "revision": 1, "source_id": sid}],
            "review_required": False, "source_file": location, "source_files": [location],
        }
        assert raw == json.dumps(expected, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    path.write_text("\n" + text, encoding="utf-8")
    project(graph, tmp_path)
    updated = json.loads(conn.execute("SELECT properties FROM relations WHERE relation_type='imports'").fetchone()[0])
    assert updated["evidence"] == [{"location": location, "revision": 2, "source_id": sid}]
    assert updated["imported_names"] == ["실행"] and updated["line"] == 2


def test_bulk_enrollment_rolls_back_missing_owner_and_rejects_existing_scope(graph, tmp_path):
    scope = register(graph, tmp_path)
    (tmp_path / "many.py").write_bytes(
        b"".join(f"def f{i}(): pass\n".encode() for i in range(520))
    )
    conn = graph.conn
    skipped = []
    conn.create_function("remember_target", 1, skipped.append)
    conn.executescript("""
        CREATE TRIGGER skip_owner BEFORE INSERT ON lifecycle_managed WHEN NEW.kind='relation'
        BEGIN SELECT remember_target(NEW.target_id); SELECT RAISE(IGNORE); END;
    """)
    with pytest.raises(ValueError, match="incomplete lifecycle batch"):
        project(graph, tmp_path)
    for table in ("lifecycle_managed", "lifecycle_sources", "lifecycle_evidence", "entities"):
        assert not conn.execute(f"SELECT 1 FROM {table}").fetchone()
    conn.execute("DROP TRIGGER skip_owner")
    conn.execute("INSERT INTO lifecycle_managed VALUES ('relation', ?, 'other')", (skipped[0],))
    conn.commit()
    with pytest.raises(ValueError, match="target_id collision across scopes"):
        project(graph, tmp_path)
    assert not conn.execute("SELECT 1 FROM lifecycle_sources").fetchone()
    conn.execute("DELETE FROM lifecycle_managed WHERE scope_id='other'")
    conn.commit()
    result = project(graph, tmp_path)
    assert conn.execute("SELECT count(*) FROM lifecycle_managed WHERE scope_id=?", (scope,)).fetchone()[0] == (
        result["entities"] + result["relations"]
    )


def test_skipped_file_is_parsed_again_only_when_its_content_changes(graph, tmp_path):
    register(graph, tmp_path)
    (tmp_path / "ok.py").write_bytes(b"def ok(): pass\n")
    bad = tmp_path / "bad.py"
    bad.write_bytes(b"def first(:\n")
    conn = graph.conn

    def errors(**kwargs):
        return [f["error"] for f in project(graph, tmp_path, **kwargs)["skipped_files"]]

    def stored():
        return conn.execute("SELECT parser, content_hash FROM lifecycle_project_skipped").fetchall()

    assert "syntax error" in errors()[0] and len(stored()) == 1
    # Relabel the record: only a scan that reuses it reports the label.
    conn.execute("UPDATE lifecycle_project_skipped SET error='remembered'")
    conn.commit()
    assert errors() == ["remembered"]
    # A full scan retries and replaces the record.
    assert "syntax error" in errors(full_scan=True)[0]
    assert "syntax error" in errors()[0]
    conn.execute("UPDATE lifecycle_project_skipped SET error='remembered'")
    conn.commit()
    # Another parser build retries once and records its own result.
    conn.execute("UPDATE lifecycle_project_skipped SET parser='old'")
    conn.commit()
    assert "syntax error" in errors()[0]
    assert stored()[0][0] != "old"
    conn.execute("UPDATE lifecycle_project_skipped SET error='remembered'")
    conn.commit()
    bad.write_bytes(b"def second(:\n")
    assert "syntax error" in errors()[0]
    bad.write_bytes(b"def fixed(): pass\n")
    fixed = project(graph, tmp_path)
    assert fixed["skipped"] == 0 and fixed["new_files"] == 1 and not stored()
    assert project(graph, tmp_path)["unchanged"] == 2


def test_bulk_scan_skips_invalid_files_and_retries_them(graph, tmp_path):
    register(graph, tmp_path)
    paths = [tmp_path / f"part{i:03}.py" for i in range(80)]
    for i, path in enumerate(paths):
        path.write_bytes(f"def f{i}(): pass\n".encode())
    paths[9].write_bytes(b"def first(:\n")
    paths[71].write_bytes(b"from part009 import f9\ndef f71(): f9()\n")
    paths[72].write_bytes(b"def second(:\n")
    first = project(graph, tmp_path)
    assert [f["path"] for f in first["skipped_files"]] == ["part009.py", "part072.py"]
    assert first["parsed_files"] == len(paths) - 2 and first["total"] == len(paths) - 2
    assert calls(graph) == {("f71", "call_target", "f9", None)}
    assert graph.conn.execute("SELECT count(*) FROM lifecycle_project_files").fetchone()[0] == 78
    paths[9].write_bytes(b"def f9(): pass\n")
    retry = project(graph, tmp_path)
    assert retry["new_files"] == 1 and retry["skipped"] == 1
    assert calls(graph) == {("f71", "function", "f9", "part009.py")}
    # A previously indexed file keeps its facts while broken, and is retried without a stamp.
    paths[9].write_bytes(b"def earlier(:\n")
    broken = project(graph, tmp_path)
    assert broken["skipped"] == 2 and broken["changed"] == 0 and broken["unchanged"] == 79
    assert calls(graph) == {("f71", "function", "f9", "part009.py")}
    assert graph.conn.execute(
        "SELECT stamp FROM lifecycle_project_files WHERE path='part009.py'"
    ).fetchone()[0] is None
    paths[72].write_bytes(b"def f72(): pass\n")
    paths[9].write_bytes(b"def renamed(): pass\n")
    diff = project(graph, tmp_path)
    assert diff["skipped"] == 0 and diff["parsed_files"] == 2
    assert diff["affected"] == ["part009.py", "part071.py", "part072.py"]
    assert graph.query("search:renamed")["count"]
    assert calls(graph) == {("f71", "call_target", "f9", None)}


def test_bulk_project_restores_page_cache_after_rollback(graph, tmp_path):
    register(graph, tmp_path)
    (tmp_path / "bulk.py").write_bytes(
        b"".join(f"def f{i}(): pass\n".encode() for i in range(2100))
    )
    conn = graph.conn
    conn.executescript("""
        PRAGMA cache_size=-2000;
        CREATE TRIGGER interrupt BEFORE INSERT ON entity_history
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;
    """)
    with pytest.raises(sqlite3.IntegrityError, match="interrupted"):
        project(graph, tmp_path)
    assert conn.execute("PRAGMA cache_size").fetchone()[0] == -2000
    assert not conn.execute("SELECT 1 FROM lifecycle_sources").fetchone()
    assert not graph.query("search:f2099")["count"]
    conn.executescript("DROP TRIGGER interrupt; PRAGMA cache_size=-8192;")
    assert project(graph, tmp_path)["entities"] >= 2100
    assert conn.execute("PRAGMA cache_size").fetchone()[0] == -8192
    assert graph.query("search:f2099")["count"] == 1
    (tmp_path / "bulk.py").write_bytes(b"def replacement(): pass\n")
    project(graph, tmp_path)
    assert not graph.query("search:f2099")["count"]
    assert graph.query("search:replacement")["count"] == 1


def test_project_cache_damage_rebuilds_from_disk_and_rolls_back(graph, tmp_path):
    register(graph, tmp_path)
    provider = tmp_path / "provider.py"
    provider.write_bytes(b"def run(): pass\n")
    (tmp_path / "use.py").write_bytes(b"from provider import run\ndef use(): run()\n")
    assert project(graph, tmp_path)["cross_file_calls"] == 1
    conn = graph.conn
    conn.executescript("""
        UPDATE lifecycle_project_files SET facts='{}' WHERE path='use.py';
        CREATE TRIGGER fail_cache BEFORE INSERT ON lifecycle_project_files
        BEGIN SELECT RAISE(ABORT,'cache unavailable'); END;
    """)
    provider.write_bytes(b"def new(): pass\n")
    preview = project(graph, tmp_path, dry_run=True)
    assert preview["parsed_files"] == preview["cache_writes"] == 2
    with pytest.raises(sqlite3.Error, match="cache unavailable"):
        project(graph, tmp_path)
    assert ("use", "function", "run", "provider.py") in calls(graph)
    assert conn.execute("SELECT revision FROM lifecycle_sources").fetchone()[0] == 1
    assert conn.execute("SELECT count(*) FROM lifecycle_project_files").fetchone()[0] == 2
    conn.execute("DROP TRIGGER fail_cache")
    assert project(graph, tmp_path) == preview
    assert ("use", "call_target", "run", None) in calls(graph)
    conn.execute("DROP TABLE lifecycle_project_files")
    provider.write_bytes(b"def run(): pass\n")
    rebuilt = project(graph, tmp_path)
    assert rebuilt["parsed_files"] == 2 and rebuilt["cross_file_calls"] == 1
    assert ("use", "function", "run", "provider.py") in calls(graph)
    assert project(graph, tmp_path)["hashed_files"] == 0


@pytest.mark.skipif(not shutil.which("git"), reason="Git executable not installed")
def test_project_git_changes_are_supplemental_hints(graph, tmp_path, monkeypatch, capsys):
    from mnemosyne.cli import main

    for key in list(os.environ):
        if key.startswith("GIT_"):
            monkeypatch.delenv(key)
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", os.devnull)
    root = tmp_path / "repo"
    root.mkdir()
    register(graph, root)

    def git(*args):
        subprocess.run(["git", *args], cwd=root, check=True, capture_output=True, timeout=10)

    git("init", "-q")
    staged = root / "한 글.py"
    unstaged = root / "b.py"
    original = b"def first(): pass\n"
    staged.write_bytes(original)
    unstaged.write_bytes(b"def second(): pass\n")
    (root / "stable.py").write_bytes(b"def stable(): pass\n")
    (root / ".gitignore").write_bytes(b"ignored.py\n")
    git("add", ".")
    assert project(graph, root, git_changes=True)["new_files"] == 3
    assert project(graph, root, git_changes=True)["hashed_files"] == 3
    git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "seed")
    staged.write_bytes(b"def third(): pass\n")
    git("add", "--", staged.name)
    unstaged.write_bytes(b"def fourth(): pass\n")
    (root / "untracked.py").write_bytes(b"def fifth(): pass\n")
    (root / "ignored.py").write_bytes(b"def sixth(): pass\n")
    args = [
        "ingest",
        "index",
        str(root),
        "--db-path",
        str(graph.db_path),
        "--code",
        "--project-graph",
    ]
    main([*args, "--git-changes"])
    diff = json.loads(capsys.readouterr().out)
    assert diff["hashed_files"] == 4 and diff["changed"] == diff["new_files"] == 2
    assert project(graph, root, git_changes=True)["hashed_files"] == 3
    main([*args, "--changed", "stable.py", "--changed", "b.py", "--dry-run"])
    assert json.loads(capsys.readouterr().out)["hashed_files"] == 2
    main([*args, "--full-scan", "--dry-run"])
    assert json.loads(capsys.readouterr().out)["hashed_files"] == 5
    git("restore", "--staged", "--worktree", "--", staged.name)
    git("mv", "--", "stable.py", "moved.py")
    unstaged.unlink()
    diff = project(graph, root, git_changes=True)
    assert diff["changed"] == diff["new_files"] == 1 and diff["removed"] == 2
    assert graph.query("search:first")["count"] and not graph.query("search:third")["count"]
    assert not graph.query("search:fourth")["count"]
    assert project(graph, root, full_scan=True)["affected"] == []


def test_project_delta_preserves_untouched_history_and_provenance(graph, tmp_path):
    register(graph, tmp_path)
    provider = tmp_path / "provider.py"
    provider.write_bytes(b"def run(): return 1\n")
    (tmp_path / "worker.py").write_bytes(b"from provider import run\ndef work(): return run()\n")
    (tmp_path / "app.py").write_bytes(b"from worker import work\ndef start(): return work()\n")
    (tmp_path / "spare.py").write_bytes(b"def spare(): pass\n")
    project(graph, tmp_path)
    conn = graph.conn
    conn.executescript("""
        CREATE TABLE embeddings(entity_id TEXT PRIMARY KEY, vector BLOB);
        INSERT INTO embeddings SELECT id,x'01' FROM entities WHERE type='function';
        CREATE TRIGGER deny_fact_update BEFORE UPDATE OF facts,digest ON lifecycle_project_files
        BEGIN SELECT RAISE(ABORT,'unexpected fact write'); END;
    """)

    def history():
        return [tuple(r) for r in conn.execute("SELECT * FROM entity_history ORDER BY id")]

    initial = history()
    old_hash = _project_checkpoint(conn)[1]
    file_sql = "SELECT content_hash,facts FROM lifecycle_project_files WHERE path='provider.py'"
    _, facts = conn.execute(file_sql).fetchone()
    provider.write_bytes(b"def run(): return 2\n")
    body = project(graph, tmp_path)
    assert body["affected"] == ["app.py", "provider.py", "worker.py"]
    assert body["parsed_files"] == 1 and body["relinked_files"] == 0
    assert body["cache_reads"] == 1
    assert body["entities"] == body["relations"] == body["retired"] == 0
    assert body["cache_writes"] == 1 and body["fact_writes"] == 0
    assert history() == initial
    assert conn.execute("SELECT count(*) FROM embeddings").fetchone()[0] == 4
    revision, digest, version = conn.execute(
        "SELECT revision,content_hash,source_version FROM lifecycle_sources"
    ).fetchone()
    assert revision == 2 and digest == version != old_hash
    assert tuple(conn.execute(file_sql).fetchone()) == (
        hashlib.sha256(provider.read_bytes()).hexdigest(),
        facts,
    )
    conn.execute("DROP TRIGGER deny_fact_update")

    # Same ID, different location: one payload changes; references still have valid endpoints.
    provider.write_bytes(b"\ndef run(): return 2\n")
    moved = project(graph, tmp_path)
    assert moved["entities"] == moved["retired"] == moved["relinked_files"] == 1
    assert moved["fact_writes"] == 1
    assert conn.execute(file_sql).fetchone()[1] != facts
    assert moved["relations"] == 0 and len(history()) == len(initial) + 1
    assert {
        r[0] for r in conn.execute("SELECT name FROM embeddings JOIN entities ON id=entity_id")
    } == {"work", "start", "spare"}
    assert ("work", "function", "run", "provider.py") in calls(graph)
    provider.write_bytes(b"\ndef new(): return 2\n")
    preview = project(graph, tmp_path, dry_run=True)
    assert preview["relinked_files"] == 2 and preview["affected"] == body["affected"]
    assert project(graph, tmp_path) == preview
    assert ("work", "call_target", "run", None) in calls(graph)
    assert ("start", "function", "work", "worker.py") in calls(graph)
    assert not conn.execute(
        "SELECT 1 FROM entities WHERE name='run' AND type='function'"
    ).fetchone()

    # Version tokens and per-revision additions must reconstruct the current complete snapshot.
    active = {}
    for rev, token in conn.execute(
        "SELECT revision,token FROM lifecycle_versions ORDER BY revision"
    ):
        retired = json.loads(token).get("retired")
        if retired is None:
            active.clear()
        else:
            for key in retired:
                del active[tuple(key)]
        for kind, target, payload in conn.execute(
            "SELECT kind,target_id,payload FROM lifecycle_evidence WHERE revision=?", (rev,)
        ):
            assert (kind, target) not in active
            active[kind, target] = (rev, payload)
    assert active == {
        (kind, target): (rev, payload)
        for kind, target, rev, payload in conn.execute(
            "SELECT kind,target_id,revision,payload FROM lifecycle_evidence WHERE active=1"
        )
    }
    assert {rev for rev, _ in active.values()} == {1, 4}


def test_incremental_unresolved_ambiguity_and_reversion_match_clean_rebuild(graph, tmp_path):
    root = tmp_path / "source"
    root.mkdir()
    register(graph, root)
    (root / "entry.ts").write_bytes(
        b'import {run} from "./task"; export function call() { run(); }'
    )
    (root / "client.py").write_bytes(b"from worker import fn\ndef use(): return fn()\n")
    (root / "other.py").write_bytes(b"def fn(): pass\n")
    with closing(sqlite3.connect(tmp_path / "seed.db")) as seed:
        graph.conn.backup(seed)

    def state(conn):
        payloads = {
            (kind, target): json.loads(payload)
            for kind, target, payload in conn.execute(
                "SELECT kind,target_id,payload FROM lifecycle_evidence WHERE active=1"
            )
        }
        projected = {}
        for table, fields in (
            ("entities", "type,name"),
            ("relations", "source_id,target_id,relation_type"),
        ):
            for key, props, *values in conn.execute(
                f"SELECT id,properties,scope_id,source_channel,{fields} FROM {table}"
            ):
                props = json.loads(props)
                for evidence in props["evidence"]:
                    evidence.pop("revision")
                projected[table, key] = values, props
        return payloads, projected, _project_checkpoint(conn)

    def compare(expected):
        stats = project(graph, root)
        fresh = tmp_path / "clean.db"
        with (
            closing(sqlite3.connect(tmp_path / "seed.db")) as seed,
            closing(sqlite3.connect(fresh)) as clone,
        ):
            seed.backup(clone)
            clean = index_path(fresh, root, code=True, project_graph=True)
            assert clean["cross_file_calls"] == stats["cross_file_calls"] == expected
            assert clean["dependencies"] == stats["dependencies"]
            assert state(graph.conn) == state(clone)

    compare(0)
    for action, row in (("INSERT", "NEW"), ("UPDATE", "OLD"), ("DELETE", "OLD")):
        graph.conn.execute(f"""
            CREATE TRIGGER keep_other_{action} BEFORE {action} ON lifecycle_project_files
            WHEN {row}.path='other.py' BEGIN SELECT RAISE(ABORT,'unrelated write'); END
        """)
    (root / "task.ts").write_bytes(b"export function run() {}")
    (root / "worker.py").write_bytes(b"def fn(): pass\n")
    compare(2)
    (root / "task.js").write_bytes(b"export function run() {}")
    (root / "worker.py").write_bytes(b"def fn(): pass\ndef fn(): pass\n")
    compare(0)
    (root / "task.js").unlink()
    (root / "worker.py").write_bytes(b"def fn(): pass\n")
    compare(2)
    (root / "worker.py").unlink()
    (root / "task.ts").unlink()
    compare(0)
    assert _project_checkpoint(graph.conn)[3]["client.py"] is None
    (root / "worker.py").write_bytes(b"def fn(): pass\n")
    compare(1)
    assert _project_checkpoint(graph.conn)[3]["client.py"] == ["worker.py"]

    # A suffix can leave imports and calls unchanged but resolve a formerly missing name.
    client = root / "client.py"
    original = client.read_bytes() + b"def dispatch(): return late() + late()\n"
    client.write_bytes(original)
    compare(1)
    client.write_bytes(original + b"def spare(): pass\n")
    compare(1)
    client.write_bytes(original + b"def spare(): pass\ndef late(): pass\n")
    compare(1)
    assert ("dispatch", "function", "late", "client.py") in calls(graph)
    client.write_bytes(original)
    compare(1)
    assert ("dispatch", "call_target", "late", None) in calls(graph)

    # A provider's unrelated export must not disturb existing callers. A competing
    # export with the same name must still make the imported call ambiguous.
    provider = root / "worker.py"
    provider.write_bytes(b"def fn(): pass\ndef extra(): pass\n")
    compare(1)
    provider.write_bytes(provider.read_bytes() + b"def fn(): pass\n")
    compare(0)
    provider.write_bytes(b"def fn(): pass\n")
    compare(1)

    # An unchanged declaration can gain or lose calls without moving or changing its ID.
    (root / "worker.py").write_bytes(b"def fn(): return helper()\ndef helper(): pass\n")
    compare(1)
    (root / "worker.py").write_bytes(b"def fn(): return other()\ndef helper(): pass\n")
    compare(1)
    (root / "worker.py").write_bytes(b"def fn(): return other()\n\ndef helper(): pass\n")
    compare(1)

    # The same symbol index can denote a different target after a default-export rename.
    (root / "use.ts").write_bytes(b'import task from "./provider"; export function use() { task(); }')
    provider = root / "provider.ts"
    for name in ("first", "second"):
        provider.write_bytes(f"export default function {name}() {{}}".encode())
        compare(2)
        assert ("use", "function", name, "provider.ts") in calls(graph)


def test_body_only_delta_publishes_pending_legacy_relation(graph, tmp_path):
    register(graph, tmp_path)
    path = tmp_path / "job.py"
    path.write_bytes(b"def run(): return 1\n")
    project(graph, tmp_path)
    conn = graph.conn
    edge = dict(conn.execute("SELECT * FROM relations WHERE relation_type='defines'").fetchone())
    edge["properties"] = {"legacy": True}
    conn.execute(
        "INSERT INTO lifecycle_legacy VALUES ('relation',?,?)", (edge["id"], json.dumps(edge))
    )
    conn.commit()

    path.write_bytes(b"def run(): return 2\n")
    stats = project(graph, tmp_path, changed_paths=[path.name])
    assert stats["changed"] == 1 and stats["fact_writes"] == 0
    assert stats["entities"] == stats["relations"] == stats["retired"] == 0
    props = conn.execute("SELECT properties FROM relations WHERE id=?", (edge["id"],)).fetchone()
    assert json.loads(props[0])["legacy"] is True
    assert not conn.execute("SELECT 1 FROM lifecycle_projection_dirty").fetchone()


def test_delta_cannot_bypass_source_contract_or_revive_hidden_targets(graph, tmp_path):
    from tests.test_lifecycle import change

    scope = register(graph, tmp_path)
    provider = tmp_path / "provider.py"
    provider.write_bytes(b"def run(): return 1\n")
    consumer = tmp_path / "client.py"
    consumer.write_bytes(b"from provider import run\ndef call(): run()\n")
    project(graph, tmp_path)
    conn = graph.conn
    sid, token = conn.execute("SELECT source_id,token FROM lifecycle_versions").fetchone()
    with pytest.raises(lifecycle.LifecycleError, match="only complete"):
        lifecycle.LifecycleStore(graph).apply(
            dict(
                json.loads(token),
                action="replace",
                job_id="external",
                source_id=sid,
                complete=False,
                entities=[],
                relations=[],
                retired=[],
                checkpoint={},
            )
        )
    target = conn.execute(
        "SELECT id FROM entities WHERE type='function' AND name='run'"
    ).fetchone()[0]
    hidden = change(graph, "exclude", target, scope=scope)
    consumer.write_bytes(b"from provider import run\ndef call():\n    run()\n")
    assert project(graph, tmp_path)["relinked_files"] == 1
    assert not calls(graph)
    change(graph, "restore", target, scope=scope, record_id=hidden["record_id"])
    assert ("call", "function", "run", "provider.py") in calls(graph)
    conn.execute("DROP TRIGGER lifecycle_project_retire")
    provider.write_bytes(b"def run(): return 2\n")
    with pytest.raises(ValueError, match="incomplete projection schema"):
        project(graph, tmp_path, changed_paths=[provider.name])
    provider.unlink()
    with pytest.raises(ValueError, match="incomplete projection schema"):
        project(graph, tmp_path)
    assert ("call", "function", "run", "provider.py") in calls(graph)


def test_registered_project_boundaries_and_exclusions(graph, tmp_path):
    outer = tmp_path / "outer"
    inner = outer / "inner"
    inner.mkdir(parents=True)
    (outer / "a.py").write_bytes(b"from inner.lib import private\ndef use(): return private()\n")
    (inner / "lib.py").write_bytes(b"def private(): pass\n")
    with pytest.raises(ValueError, match="registered"):
        project(graph, outer)
    scope = register(graph, outer)
    other = register(graph, inner)
    with pytest.raises(ValueError, match="scope"):
        project(graph, outer, scope_id=other)
    with pytest.raises(ValueError, match="isolated"):
        project(graph, outer, source_channel="work-slack")
    assert project(graph, inner)["total"] == 1
    stats = project(graph, outer)
    assert stats["total"] == 1 and stats["cross_file_calls"] == stats["dependencies"] == 0
    assert calls(graph) == {("use", "call_target", "private", None)}
    with pytest.raises(ValueError, match="mix"):
        index_documents(graph, outer, code=True, scope_id=scope)
    with pytest.raises(ValueError, match="filtered"):
        project(graph, outer, exclude_paths=[outer])
    with pytest.raises(ValueError, match="channel"):
        project(graph, outer, source_channel="other")
    assert project(graph, outer, exclude_paths=[outer / "a.py"])["removed"] == 1
    assert not graph.query("entity:module@project:outer")["count"]
    assert graph.query("entity:module@project:inner")["count"] == 1
    assert project(graph, outer)["new_files"] == 1


def test_project_cli_and_no_silent_mode_switch(graph, tmp_path, capsys, monkeypatch):
    from mnemosyne.cli import main

    scope = register(graph, tmp_path)
    (tmp_path / "a.py").write_bytes(b"def run(): pass\n")
    args = ["ingest", "index", str(tmp_path), "--db-path", str(graph.db_path), "--project-graph"]
    with pytest.raises(SystemExit) as exc:
        main(args)
    assert exc.value.code and "requires --code" in capsys.readouterr().err
    main([*args, "--code", "--dry-run"])
    assert json.loads(capsys.readouterr().out)["new_files"] == 1
    index_documents(graph, tmp_path, code=True, scope_id=scope)
    with pytest.raises(ValueError, match="mix"):
        project(graph, tmp_path)
    monkeypatch.setattr(lifecycle, "_native", None)
    with pytest.raises(ValueError, match="GRAPH_PROJECT_CODE_FORMAT"):
        project(graph, tmp_path)


def test_watch_cli_reconciles_registration_and_idle_period(graph, tmp_path, monkeypatch, capsys):
    from mnemosyne.cli import main
    from scripts.smoke_native import watch

    root = tmp_path / "workspace"
    nested = root / "nested"
    nested.mkdir(parents=True)
    register(graph, root)
    (nested / "lib.py").write_bytes(b"def private(): pass\n")
    client = root / "app.py"
    client.write_bytes(b"from nested.lib import private\ndef run(): private()\n")
    args = ["ingest", "watch", str(root), "--db-path", str(graph.db_path)]
    env = dict(os.environ, HOME=str(tmp_path), USERPROFILE=str(tmp_path), PYTHONUTF8="1")
    command = [sys.executable, "-m", "mnemosyne", *args, "--reconcile-secs", "1"]
    with watch(command, Path(__file__).resolve().parents[1], env) as (messages, _):

        def receive():
            _, line = messages.get(timeout=10)
            assert line, "wheel watcher exited"
            return json.loads(line)

        ready = receive()
        assert ready["event"] == "ready" and ready["stats"]["cross_file_calls"] == 1
        assert not ready["stats"]["graph_cache_hit"]
        client.write_bytes(b"from nested.lib import private\ndef update(): private()\n")
        edit = receive()
        assert edit["mode"] == "paths" and edit["stats"]["hashed_files"] == 1
        assert edit["stats"]["graph_cache_hit"] and edit["stats"]["cache_hits"] == 2
        assert edit["stats"]["cache_reads"] == 0
        assert calls(graph) == {("update", "function", "private", "nested/lib.py")}
        register(graph, nested)
        client.write_bytes(b"from nested.lib import private\ndef after(): private()\n")
        external = receive()
        assert external["reason"] == "external" and external["stats"]["removed"] == 1
        assert not external["stats"]["graph_cache_hit"] and not external["stats"]["cache_hits"]
        assert calls(graph) == {("after", "call_target", "private", None)}
        periodic = receive()
        assert periodic["reason"] == "periodic" and periodic["stats"]["hashed_files"] == 1
        assert not periodic["stats"]["graph_cache_hit"]
        assert periodic["stats"]["parsed_files"] == 0
        assert graph.conn.execute("SELECT revision FROM lifecycle_sources").fetchone()[0] == 3

    monkeypatch.setattr(lifecycle, "_native", None)
    with pytest.raises(SystemExit) as exc:
        main(args)
    assert exc.value.code and "GRAPH_PROJECT_WATCH_FORMAT" in capsys.readouterr().err


def test_watch_rewire_rollback_and_rebuild(graph, tmp_path):
    from scripts.smoke_native import watch

    root = tmp_path / "workspace"
    root.mkdir()
    register(graph, root)
    left, right, worker, view = (root / f"{name}.py" for name in ("a", "b", "worker", "view"))
    left.write_bytes(b"def run(): return 1\n")
    right.write_bytes(b"def run(): return 2\n")
    use_a = b"from a import run\ndef work(): run()\n#" + b"x" * (192 * 1024) + b"\n"
    use_b = use_a.replace(b"from a", b"from b")
    worker.write_bytes(use_a)
    view.write_bytes(b"from worker import work\ndef show(): work()\n")
    conn = graph.conn
    with closing(sqlite3.connect(tmp_path / "clean.db")) as clean:
        conn.backup(clean)
    project(graph, root)
    # Install before startup so the failed write runs against a warm resident graph.
    conn.executescript("""
        CREATE TRIGGER deny_rewire BEFORE INSERT ON lifecycle_jobs
        WHEN (SELECT revision FROM lifecycle_sources) = 5
        BEGIN SELECT RAISE(ABORT,'denied'); END;
    """)
    command = [
        sys.executable,
        "-m",
        "mnemosyne",
        "ingest",
        "watch",
        root,
        "--db-path",
        graph.db_path,
    ]
    env = dict(os.environ, HOME=str(tmp_path), USERPROFILE=str(tmp_path), PYTHONUTF8="1")
    with watch(command, Path(__file__).resolve().parents[1], env) as (messages, _):

        def receive(event="indexed"):
            _, line = messages.get(timeout=10)
            assert line, "wheel watcher exited"
            reply = json.loads(line)
            assert reply["event"] == event, reply
            return reply

        assert receive("ready")["stats"]["unchanged"] == 4
        worker.write_bytes(use_b)
        rewire = receive()["stats"]
        assert rewire["graph_cache_hit"] and rewire["cache_reads"] == 3
        assert rewire["affected"] == ["view.py", "worker.py"]
        assert ("work", "function", "run", "b.py") in calls(graph)
        left.write_bytes(b"def run(): return 3\n")
        assert receive()["stats"]["affected"] == ["a.py"]
        right.write_bytes(b"def run(): return 4\n")
        warm = receive()["stats"]
        assert warm["affected"] == ["b.py", "view.py", "worker.py"]
        assert warm["cache_reads"] == 0 and warm["relinked_files"] == 0
        worker.write_bytes(use_a)
        assert "denied" in receive("error")["message"]
        assert ("work", "function", "run", "b.py") in calls(graph)
        conn.execute("DROP TRIGGER deny_rewire")
        left.write_bytes(b"def run(): return 5\n")
        recovery = receive()
        assert recovery["reason"] == "recovery" and not recovery["stats"]["graph_cache_hit"]
        assert recovery["stats"]["changed"] == 2 and recovery["stats"]["hashed_files"] == 4
        assert ("work", "function", "run", "a.py") in calls(graph)
        right.write_bytes(b"def run(): return 6\n")
        assert receive()["stats"]["affected"] == ["b.py"]

        # Reuse a linked slice across a body edit, but not a provider rename.
        worker.write_bytes(b"\xef\xbb\xbf" + use_b.replace(b"\n", b"\r\n"))
        assert receive()["stats"]["cross_file_calls"] == 2
        worker.write_bytes(use_b + b"# body\n")
        assert receive()["stats"]["relinked_files"] == 0
        worker.write_bytes(use_a)
        assert receive()["stats"]["cross_file_calls"] == 2
        left.write_bytes(b"def renamed(): pass\n")
        assert receive()["stats"]["cross_file_calls"] == 1
        assert ("work", "call_target", "run", None) in calls(graph)
        worker.write_bytes(use_b)
        assert receive()["stats"]["cross_file_calls"] == 2
        assert ("work", "function", "run", "b.py") in calls(graph)

    index_path(tmp_path / "clean.db", root, code=True, project_graph=True)
    with closing(sqlite3.connect(tmp_path / "clean.db")) as clean:
        for query in (
            "SELECT content_hash,checkpoint FROM lifecycle_sources",
            "SELECT kind,target_id,payload FROM lifecycle_evidence WHERE active=1",
        ):
            assert {tuple(row) for row in conn.execute(query)} == set(clean.execute(query))


def test_linked_languages_and_go_module_change(graph, tmp_path):
    register(graph, tmp_path)
    files = {
        "client.tsx": 'import {handle as h} from "./web"; export function View() { return <p>{h()}</p> }',
        "web/index.ts": "export function handle() { return 1; }",
        "viewer.jsx": 'import job from "./work"; export function runJs() { return job() }',
        "work.js": "export default function work() { return 1; }",
        "go.mod": "module example.org/demo\n",
        "cmd/main.go": 'package main\nimport task "example.org/demo/util"\nfunc main() { task.Work() }\n',
        "util/task.go": "package util\nfunc Work() {}\n",
        "src/lib.rs": "mod tools; use crate::tools::run as invoke; pub fn entry() { invoke(); }",
        "src/tools.rs": "pub fn run() {}",
    }
    for rel, body in files.items():
        path = tmp_path / rel
        path.parent.mkdir(exist_ok=True)
        path.write_text(body, encoding="utf-8")
    stats = project(graph, tmp_path)
    assert stats["total"] == 8 and stats["cross_file_calls"] == 4
    assert calls(graph) == {
        ("View", "function", "handle", "web/index.ts"),
        ("runJs", "function", "work", "work.js"),
        ("main", "function", "Work", "util/task.go"),
        ("entry", "function", "run", "src/tools.rs"),
    }
    (tmp_path / "go.mod").write_bytes(b"module example.org/renamed\n")
    diff = project(graph, tmp_path)
    assert diff["parsed_files"] == 0 and diff["affected"] == ["cmd/main.go", "util/task.go"]
    assert diff["cross_file_calls"] == 3
    assert ("main", "call_target", "task.Work", None) in calls(graph)


def test_project_ambiguous_shadowed_and_dynamic_references(graph, tmp_path):
    register(graph, tmp_path)
    (tmp_path / "lib.py").write_bytes(b"def safe(): pass\n")
    (tmp_path / "shadow.py").write_bytes(b"from lib import safe\ndef caller(safe): return safe()\n")
    (tmp_path / "dynamic.py").write_bytes(
        b"import lib\ndef lookup(factory): return factory().lib.safe()\n"
    )
    (tmp_path / "dup.py").write_bytes(b"def f(): pass\ndef f(): pass\n")
    (tmp_path / "dupcall.py").write_bytes(b"from dup import f\ndef uncertain(): return f()\n")
    (tmp_path / "remote.js").write_bytes(
        b'import x from "https://example.org/?token=hidden_url"; x("hidden_arg");'
    )
    assert project(graph, tmp_path)["cross_file_calls"] == 0
    assert ("caller", "call_target", "safe", None) in calls(graph)
    assert ("uncertain", "call_target", "f", None) in calls(graph)
    assert (
        "hidden_"
        not in graph.conn.execute("SELECT checkpoint FROM lifecycle_sources").fetchone()[0]
    )
    assert not graph.conn.execute(
        "SELECT 1 FROM lifecycle_project_files WHERE instr(facts,'hidden_')"
    ).fetchone()
