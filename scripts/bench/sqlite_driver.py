"""Time the installed core on disposable WAL databases, not a user store.

Run once per wheel in separate interpreters (PYTHONPATH can select the wheel).
Both paths include the same KnowledgeGraph/NetworkX work and disk sync policy.
"""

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
from mnemosyne.graph.knowledge_graph import Entity, KnowledgeGraph


def measure(path):
    samples = {"update": [], "replace": [], "replay": []}
    with closing(KnowledgeGraph(str(path))) as kg:
        store = lifecycle.LifecycleStore(kg)
        _ = kg.nx_graph  # Include cache maintenance in the measured writes.
        mode = "memory" if path == ":memory:" else "wal"
        assert kg.conn.execute("PRAGMA journal_mode").fetchone()[0] == mode
        row = kg.add_entity(Entity("single", "test", "single", {}, "", ""))
        items = [{"id": str(i), "name": f"노드 {i}", "type": "test"} for i in range(100)]
        edges = [{"id": f"e{i}", "source_id": str(i), "target_id": str(i + 1),
                  "relation_type": "next"} for i in range(99)]
        for revision in range(1, 24):
            token = dict(source_id="fixture", revision=revision, source_version=str(revision),
                         content_hash=f"hash-{revision}", extractor_version="1", ontology_version="1")
            store.apply(dict(action="observe", location="app://fixture", kind="test",
                             source_channel="test", **token))
            items[0]["properties"] = {"revision": revision}
            request = dict(action="replace", job_id=f"job-{revision}", complete=True,
                           checkpoint={"cursor": revision}, entities=items, relations=edges, **token)
            start = perf_counter_ns()
            for _ in range(10):
                kg.update_entity(row)
            updated = perf_counter_ns()
            result = store.apply(request)
            replaced = perf_counter_ns()
            replay = store.apply(request)
            end = perf_counter_ns()
            assert result["status"] == "applied" and replay["status"] == "duplicate"
            assert replay["applied_generation"] == result["generation"]
            if revision > 3:
                samples["update"].append((updated - start) / 10_000)
                samples["replace"].append((replaced - updated) / 1_000)
                samples["replay"].append((end - replaced) / 1_000)
        assert kg.get_entity("0").properties["revision"] == 23
        assert kg.get_entity("single").version == len(kg.get_entity_history("single")) == 231
        assert kg.nx_graph.number_of_edges() == 99
        assert kg.conn.execute("PRAGMA synchronous").fetchone()[0] == 1
        assert kg.conn.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
    return samples


if __name__ == "__main__":
    if lifecycle._native is None:
        raise SystemExit("A lifecycle-capable wheel is required")
    driver = "rusqlite" if getattr(lifecycle._native, "SQLITE_DRIVER_FORMAT", None) == 1 else "python-sqlite3"
    with tempfile.TemporaryDirectory() as root:
        samples = {
            f"{mode}_{case}": values
            for mode, path in (("wal", Path(root) / "bench.db"), ("memory", ":memory:"))
            for case, values in measure(path).items()
        }
    print(json.dumps({"driver": driver, "python": platform.python_version(),
                      "sqlite": sqlite3.sqlite_version, "samples_us": samples,
                      "median_us": {k: round(median(v), 2) for k, v in samples.items()}}))
