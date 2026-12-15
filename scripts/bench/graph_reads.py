"""Run once per wheel. Timings include the public API and result conversion, not setup."""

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

from mnemosyne.graph import fts, lifecycle
from mnemosyne.graph.knowledge_graph import KnowledgeGraph


def measure(read, batch):
    result = read()
    digest = hashlib.sha256(json.dumps(result, sort_keys=True, default=vars).encode()).hexdigest()
    samples = []
    for _ in range(12):
        start = perf_counter_ns()
        for _ in range(batch):
            read()
        samples.append((perf_counter_ns() - start) / (batch * 1000))
    return {"median_us": median(samples), "batch": batch, "samples_us": samples, "digest": digest}


def benchmark(db, size):
    with closing(KnowledgeGraph(str(db))) as kg:
        with kg.conn:
            kg.conn.execute("""INSERT INTO scopes (id, scope_type, name, created_at, source_channel)
                               VALUES ('p', 'project', 'bench', '2026-01-01', 'code')""")
            kg.conn.executemany("""INSERT INTO entities
                (id,type,name,properties,created_at,updated_at,scope_id,source_channel)
                VALUES (?, ?, ?, ?, '2026-01-01','2026-01-01',?, 'code')""", (
                (f'n{i}', 'task' if i % 5 == 0 else 'fn', f'node{i}',
                 '{"topic":"내부처리"}' if i % 10 == 0 else '{}', 'p' if i % 2 == 0 else 'other')
                for i in range(size)))
            kg.conn.executemany("""INSERT INTO relations
                (id,source_id,target_id,relation_type,properties,created_at,source_channel)
                VALUES (?, ?, ?, 'calls', '{}','2026-01-01','code')""", (
                (f'e{i}_{step}', f'n{i}', f'n{i + step}')
                for step in (1, 7) for i in range(size - step)))
        assert kg.query('path:node0,node8')['length'] == 2
        assert kg.query('entity:task@project:bench')['count'] == size // 10
        assert kg.get_stats()['relations'] == 2 * size - 8
        cases = {
            'get_entity': (lambda: kg.get_entity('n42'), 100),
            'get_relation': (lambda: kg.get_relation('e42_1'), 100),
            'entity': (lambda: kg.query('entity:task'), 5),
            'scoped': (lambda: kg.query('entity:task@project:bench'), 5),
            'relations': (lambda: kg.query('relation:calls'), 1),
            'search': (lambda: kg.query('search:내부처리'), 5),
            'short_path': (lambda: kg.query('path:node0,node8'), 2),
            'long_path': (lambda: kg.query(f'path:node0,node{size-1}'), 2),
            'stats': (kg.get_stats, 2),
        }
        return {'fts5': fts.fts_search_ready(kg.conn),
                'results': {name: measure(fn, batch) for name, (fn, batch) in cases.items()}}


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as root:
        runs = {n: benchmark(Path(root) / f'{n}.db', n) for n in (100, 500)}
    print(json.dumps({'python': platform.python_version(), 'sqlite': sqlite3.sqlite_version,
                      'graph_read_format': getattr(lifecycle._native, 'GRAPH_READ_FORMAT', None),
                      'runs': runs}))
