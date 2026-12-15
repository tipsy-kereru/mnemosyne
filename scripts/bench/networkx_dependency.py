"""Run in fresh processes per checkout, with and without the same Rust wheel."""

import json
import platform
import sqlite3
import sys
import tempfile
from contextlib import closing
from pathlib import Path
from time import perf_counter_ns

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from mnemosyne.experience.recall import _collaborations
from mnemosyne.graph import KnowledgeGraph, lifecycle
from scripts.bench.graph_reads import measure
from scripts.bench.networkx_cache import rss_mib
from scripts.bench.projection import replace


def benchmark(db):
    with closing(KnowledgeGraph(str(db))) as kg:
        replace(lifecycle.LifecycleStore(kg), 'hot', 1, 500)
        assert 'networkx' not in sys.modules
        before = rss_mib()
        start = perf_counter_ns()
        first = kg.query('path:노드 0,노드 2')
        first_ms = (perf_counter_ns() - start) / 1e6
        assert first['path'] == ['hot:0', 'hot:1', 'hot:2']
        after = rss_mib()
        assert kg.get_stats()['relations'] == 499
        long_query = 'path:노드 0,노드 499'
        assert kg.query(long_query)['length'] == 499
        members = ['coder', 'reviewer']
        nodes = {str(i): dict(id=str(i), members=members, owner=members[i % 2],
                              links=[{'target': str(i - 1)}] if i % 2 else []) for i in range(500)}
        assert len(dict(_collaborations(nodes))) == 500
        results = {
            'short_path': measure(lambda: kg.query('path:노드 0,노드 2'), 4),
            'long_path': measure(lambda: kg.query(long_query), 2),
            'stats': measure(kg.get_stats, 4),
            'collaboration_groups': measure(lambda: dict(_collaborations(nodes)), 4),
        }
        return dict(python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                    native=kg._read_graph is not None, networkx_loaded='networkx' in sys.modules,
                    first_path_ms=first_ms, rss_before_mib=before, rss_after_mib=after, results=results)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as root:
        print(json.dumps(benchmark(Path(root) / 'graph.db')))
