"""Compare the packaged CLI, Python module and standalone Rust CLI on one disposable DB."""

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

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))


def benchmark(packaged, native, root):
    from mnemosyne.graph import KnowledgeGraph, lifecycle
    from scripts.bench.projection import replace

    db = root / 'bench.db'
    with closing(KnowledgeGraph(str(db))) as kg:
        replace(lifecycle.LifecycleStore(kg), 'bench', 1, 500)
        assert kg.get_stats()['relations'] == 499
        assert kg.query('path:노드 0,노드 2')['length'] == 2
    commands = {'packaged': [packaged], 'module': [sys.executable, '-m', 'mnemosyne'], 'native': [native]}
    env = dict(os.environ, PYTHONPATH=str(ROOT), PYTHONUTF8='1', HOME=str(root), USERPROFILE=str(root))
    cases = {'stats': '--stats', 'entity': 'entity:test[노드 42]', 'search': 'search:노드',
             'path': 'path:노드 0,노드 2'}
    versions = {name: subprocess.check_output([*cmd, '--version'], env=env, cwd=root,
                 timeout=30).decode().strip() for name, cmd in commands.items()}
    results = {}
    for case, expression in cases.items():
        samples = {name: [] for name in commands}
        digests = set()
        for offset in range(len(commands)):
            order = list(commands)
            for name in order[offset:] + order[:offset]:
                args = [*commands[name], 'graph', 'query', '--db-path', db, '--global', expression]
                start = perf_counter_ns()
                output = subprocess.check_output(args, cwd=root, env=env, timeout=30)
                samples[name].append((perf_counter_ns() - start) / 1e6)
                result = json.loads(output)
                assert 'error' not in result, (case, name, result)
                if case in ('entity', 'search'):
                    assert result['count'] == (1 if case == 'entity' else 100)
                digests.add(hashlib.sha256(json.dumps(result, sort_keys=True).encode()).hexdigest())
        assert len(digests) == 1, (case, digests)
        results[case] = dict(expression=expression, digest=digests.pop(), samples_ms=samples,
                             median_ms={k: median(v) for k, v in samples.items()})
    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                graph_read_format=getattr(lifecycle._native, 'GRAPH_READ_FORMAT', None), versions=versions,
                executable_bytes={'packaged': packaged.stat().st_size, 'native': native.stat().st_size},
                method='500 entities, 499 edges, WAL. One --version warmup per CLI. Three rotated fresh processes per command; wall time through stdout capture and process exit, excluding JSON parsing.',
                results=results)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(temp)), indent=2))
