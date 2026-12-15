"""Compare eager and lazy checkouts in fresh processes on pre-seeded WAL files.

Run this script from each checkout with its matching native wheel. Startup runs
from application import through DB open. RSS is the whole process, not heap size.
"""

import hashlib
import json
import os
import platform
import sqlite3
import subprocess
import sys
import tempfile
from contextlib import closing
from pathlib import Path
from statistics import median
from time import perf_counter_ns

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))


def rss_mib():
    if sys.platform == 'win32':
        from win32api import GetCurrentProcess
        from win32process import GetProcessMemoryInfo

        size = GetProcessMemoryInfo(GetCurrentProcess())['WorkingSetSize']
    elif sys.platform == 'linux':
        size = int(Path('/proc/self/statm').read_text().split()[1]) * os.sysconf('SC_PAGE_SIZE')
    else:
        size = int(subprocess.check_output(['ps', '-o', 'rss=', '-p', str(os.getpid())])) * 1024
    return size / 2**20


def measure(db, total, touched):
    rss_mib()  # Load platform counters outside the application timing.
    start = perf_counter_ns()
    from mnemosyne.graph import KnowledgeGraph, lifecycle

    imported = perf_counter_ns()
    with closing(KnowledgeGraph(db)) as kg:
        opened = perf_counter_ns()
        rss_open = rss_mib()
        assert kg.conn.execute('PRAGMA journal_mode').fetchone()[0] == 'wal'
        assert kg.get_stats()['entities'] == total
        assert kg.query('path:노드 0,노드 2')['length'] == 2
        from scripts.bench.projection import replace

        store = lifecycle.LifecycleStore(kg)
        samples = [replace(store, 'hot', rev, touched) for rev in range(2, 10)][2:]
        assert kg.get_entity('hot:0').properties['value'] == 9
        loaded = 'networkx' in sys.modules
        before = rss_mib()
        access = perf_counter_ns()
        graph = kg.nx_graph
        built = perf_counter_ns()
        after = rss_mib()
        assert graph is kg.nx_graph and len(graph) == total
        assert graph.number_of_edges() == total - 1 - (touched < total)
        assert graph.nodes['hot:0']['properties']['value'] == 9
        assert kg.conn.execute('PRAGMA integrity_check').fetchone()[0] == 'ok'
        snapshot = sorted(graph.nodes(data=True)), sorted(graph.edges(data=True))
        digest = hashlib.sha256(json.dumps(snapshot, sort_keys=True).encode()).hexdigest()
    return {
        'startup_ms': (opened - start) / 1e6, 'open_ms': (opened - imported) / 1e6,
        'rss_open_mib': rss_open, 'replace_ms': median(samples), 'samples_ms': samples,
        'nx_imported_before_access': loaded, 'first_nx_ms': (built - access) / 1e6,
        'rss_before_nx_mib': before, 'rss_after_nx_mib': after, 'digest': digest,
    }


def run(root):
    from mnemosyne.graph import KnowledgeGraph, lifecycle
    from scripts.bench.projection import replace

    if getattr(lifecycle._native, 'GRAPH_READ_FORMAT', None) != 1:
        raise SystemExit('A wheel with native graph reads is required')
    results = {}
    for total, touched in ((500, 10), (500, 500), (5000, 10)):
        db = root / f'{total}-{touched}.db'
        with closing(KnowledgeGraph(str(db))) as kg:
            store = lifecycle.LifecycleStore(kg)
            if touched < total:
                replace(store, 'cold', 1, total - touched)
            replace(store, 'hot', 1, touched)
        results[f'{touched}/{total}'] = json.loads(subprocess.check_output(
            [sys.executable, __file__, str(db), str(total), str(touched)]))
    return dict(python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                projection=lifecycle._native.PROJECTION_FORMAT, results=results)


if __name__ == '__main__':
    if len(sys.argv) == 4:
        print(json.dumps(measure(sys.argv[1], int(sys.argv[2]), int(sys.argv[3]))))
    else:
        with tempfile.TemporaryDirectory() as directory:
            print(json.dumps(run(Path(directory))))
