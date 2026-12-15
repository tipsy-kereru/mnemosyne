"""Compare full, incremental and adaptive cores with identical public lifecycle operations.

Run once per installed wheel in separate processes. All databases are disposable.
The digest excludes timestamps, not provenance, versions, review state or history.
"""

import hashlib
import json
import platform
import sqlite3
import sys
import tempfile
from contextlib import closing
from pathlib import Path
from statistics import median
from time import perf_counter_ns

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from mnemosyne.graph import lifecycle
from mnemosyne.graph.knowledge_graph import KnowledgeGraph


def replace(store, name, revision, count, *, hub=False):
    token = dict(source_id=name, revision=revision, source_version=str(revision),
                 content_hash=str(revision), extractor_version="1", ontology_version="1")
    store.apply(dict(action="observe", kind="test", source_channel="test",
                     location=f"app://{name}", **token))
    nodes = [{"id": f"{name}:{i}", "type": "test", "name": f"노드 {i}"} for i in range(count)]
    if hub:
        # A second source will update this node without owning any of its edges.
        nodes[0]["id"] = "hot:0"
    else:
        nodes[0]["properties"] = {"value": revision}
    edges = [{"id": f"{name}:e{i}", "source_id": nodes[0 if hub else i]["id"], "target_id": nodes[i+1]["id"],
              "relation_type": "next"} for i in range(count - 1)]
    request = dict(action="replace", job_id=f"{name}:{revision}", complete=True,
                   checkpoint={"cursor": revision}, entities=nodes, relations=edges, **token)
    start = perf_counter_ns()
    result = store.apply(request)
    elapsed = (perf_counter_ns() - start) / 1e6
    assert result["status"] == "applied"
    return elapsed


def measure(path, total, touched, *, hub=False):
    with closing(KnowledgeGraph(str(path))) as kg:
        store = lifecycle.LifecycleStore(kg)
        _ = kg.nx_graph  # Include cache maintenance in the measured writes.
        if hub:
            assert touched == 1
            replace(store, "cold", 1, total, hub=True)
        elif total > touched:
            replace(store, "cold", 1, total - touched)
        replace(store, "hot", 1, touched)
        samples = []
        paths = set()
        for rev in range(2, 12):
            samples.append(replace(store, "hot", rev, touched))
            full = not getattr(lifecycle._native, "PROJECTION_FORMAT", None) or kg.conn.execute(
                "SELECT 1 FROM temp.lifecycle_projection_delta WHERE kind='full'"
            ).fetchone()
            paths.add("full" if full else "incremental")
        assert len(paths) == 1, paths
        assert kg.nx_graph.nodes["hot:0"]["properties"]["value"] == 11
        assert len(kg.nx_graph) == total
        assert kg.nx_graph.number_of_edges() == total - 1 - (total > touched and not hub)
        if hub:
            assert kg.nx_graph.out_degree("hot:0") == total - 1
        assert kg.conn.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        digest = hashlib.sha256()
        for table, columns, order in (
            ("entities", "id,type,name,properties,version", "id"),
            ("relations", "id,source_id,target_id,relation_type,properties,version", "id"),
            ("entity_history", "entity_id,properties,version,change_type", "id"),
            ("lifecycle_sources", "source_id,revision,state,checkpoint", "source_id"),
            ("lifecycle_jobs", "job_id,result", "job_id"),
        ):
            for row in kg.conn.execute(f"SELECT {columns} FROM {table} ORDER BY {order}"):
                digest.update(json.dumps(tuple(row)).encode())
        return {"path": paths.pop(), "median_ms": median(samples[2:]), "samples_ms": samples[2:],
                "digest": digest.hexdigest()}


if __name__ == "__main__":
    if getattr(lifecycle._native, "SQLITE_DRIVER_FORMAT", None) != 1:
        raise SystemExit("Each wheel must use the native SQLite driver")
    modes = {None: "full", 1: "incremental", 2: "adaptive", 3: "adaptive"}
    mode = modes[getattr(lifecycle._native, "PROJECTION_FORMAT", None)]
    with tempfile.TemporaryDirectory() as root:
        results = {f"{touched}/{total}": measure(Path(root) / f"{total}-{touched}.db", total, touched)
                   for total, touched in ((500, 10), (100, 10), (100, 50), (100, 75),
                                          (100, 85), (100, 90), (100, 95), (100, 100))}
        results["hub-256"] = measure(Path(root) / "hub.db", 257, 1, hub=True)
    print(json.dumps(dict(mode=mode, python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                          results=results)))
