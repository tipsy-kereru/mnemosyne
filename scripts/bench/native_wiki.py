"""Compare lifecycle Wiki publication on one disposable WAL graph. Pass PACKAGED NATIVE."""

import hashlib
import json
import os
import platform
import shutil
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


def record(results, case, mode, elapsed, index):
    content = index.read_bytes()
    digest = hashlib.sha256(content).hexdigest()
    row = results.setdefault(case, dict(sha256=digest, bytes=len(content), samples_ms={}))
    assert row['sha256'] == digest, (case, mode, digest, row['sha256'])
    row['samples_ms'].setdefault(mode, []).append(elapsed)


def benchmark(packaged, native, root):
    from mnemosyne.graph import KnowledgeGraph, lifecycle
    from mnemosyne.graph.lifecycle_wiki import read_current_wiki, rebuild_wiki
    from scripts.bench.projection import replace

    core = lifecycle._native
    if getattr(core, 'LIFECYCLE_WIKI_FORMAT', None) != 1:
        raise SystemExit('Install the lifecycle wiki wheel before comparing renderers')
    seed = root / 'seed.db'
    db = root / 'graph.db'
    token = dict(source_id='old', revision=2, source_version='2', content_hash='2',
                 extractor_version='1', ontology_version='1')
    with closing(KnowledgeGraph(str(seed))) as kg:
        store = lifecycle.LifecycleStore(kg)
        replace(store, 'bench', 1, 500)
        replace(store, 'old', 1, 1)
        store.apply(dict(token, action='observe', kind='test', source_channel='test', location='app://old'))
        before = store.status()['generation']
        assert kg.conn.execute('PRAGMA journal_mode').fetchone()[0] == 'wal'
    # Retire one independent source. The remaining rows keep their timestamps, so
    # even apply+publish must produce identical bytes across different processes.
    delete = json.dumps(dict(token, action='delete', job_id='delete', checkpoint={'cursor': 2},
                             deletion={'kind': 'explicit'})).encode()
    commands = {'packaged': [packaged], 'module': [sys.executable, '-m', 'mnemosyne'], 'native': [native]}
    env = dict(os.environ, PYTHONPATH=str(ROOT), PYTHONUTF8='1', HOME=str(root), USERPROFILE=str(root))
    versions = {name: subprocess.check_output([*cmd, '--version'], cwd=root, env=env, timeout=30).decode().strip()
                for name, cmd in commands.items()}
    results = {}
    for offset in range(3):
        order = list(commands)
        for mode in order[offset:] + order[:offset]:
            assert not Path(str(db) + '-wal').exists()
            shutil.copyfile(seed, db)
            wiki = root / f'{mode}-{offset}'
            index = wiki / 'index.md'
            for case in ('generate', 'apply_publish', 'rebuild'):
                apply = case == 'apply_publish'
                args = ['apply', '-'] if apply else ['rebuild']
                cmd = [*commands[mode], 'lifecycle', *args, '--db-path', db, '--wiki-root', wiki]
                start = perf_counter_ns()
                output = subprocess.check_output(cmd, cwd=root, env=env, input=delete if apply else None, timeout=30)
                elapsed = (perf_counter_ns() - start) / 1e6
                result = json.loads(output)
                if apply:
                    assert result['status'] == 'applied'
                    result = result['wiki']
                generation = before + (case != 'generate')
                assert result == dict(status='rebuilt', paths=[str(index)], generation=generation, wiki_dirty=False,
                                      entities=501 if case == 'generate' else 500, relations=499), result
                with closing(sqlite3.connect(db)) as conn:
                    assert conn.execute('SELECT generation,wiki_dirty,writing FROM lifecycle_state').fetchone() == (generation, 0, 0)
                    assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
                record(results, case, mode, elapsed, index)
    assert results['apply_publish']['sha256'] == results['rebuild']['sha256']
    with closing(KnowledgeGraph(str(db))) as kg:
        assert 'old:0' not in read_current_wiki(kg, wiki)
        try:
            for i in range(7):
                order = [('python', None), ('rust_wheel', core)]
                for mode, engine in (reversed(order) if i % 2 else order):
                    lifecycle._native = engine
                    start = perf_counter_ns()
                    rebuilt = rebuild_wiki(kg, wiki)
                    elapsed = (perf_counter_ns() - start) / 1e6
                    assert rebuilt == result
                    if i:
                        record(results, 'in_process', mode, elapsed, index)
        finally:
            lifecycle._native = core
    assert results['in_process']['sha256'] == results['rebuild']['sha256']
    for row in results.values():
        row['median_ms'] = {k: median(v) for k, v in row['samples_ms'].items()}
    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                versions=versions, executable_bytes={'packaged': packaged.stat().st_size, 'native': native.stat().st_size},
                method='501 nodes, 499 edges; delete one independent node on apply. Three rotated fresh-process trials after --version. In-process rebuild: six alternating pairs after one warm-up each. Includes durable publication; excludes digest checks.',
                results=results)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(temp).resolve()), indent=2))
