"""Compare native file indexing and project linking. Pass PREVIOUS_EXE NEW_EXE."""

import json
import os
import platform
import sqlite3
import subprocess
import sys
import tempfile
from collections import Counter
from contextlib import closing
from pathlib import Path
from statistics import median
from time import perf_counter_ns

REPEATS = 3
CASES = ('initial', 'unchanged', 'provider_edit')
# Two providers export the same name; neither can satisfy an unrelated external import.
SOURCES = {'provider': b'def scale(x): return x * 2\n', 'other': b'def scale(x): return x * 3\n'}
IMPORTS = {'outside': ('external', 'scale')}
AFFECTED = {'provider'}
for i in range(8):
    worker, view = f'worker{i}', f'view{i}'
    IMPORTS[worker] = ('other' if i % 2 else 'provider', 'scale')
    IMPORTS[view] = (worker, worker)
    if not i % 2:
        AFFECTED.update((worker, view))
for caller, (module, symbol) in IMPORTS.items():
    SOURCES[caller] = f'from {module} import {symbol}\ndef {caller}(x): return {symbol}(x)\n'.encode()


def expected_edges(project, edited):
    # Include the defining module of each target, not merely its spelling.
    for name in SOURCES:
        function = name if name in IMPORTS else 'shift' if edited and name == 'provider' else 'scale'
        yield 'defines', name + '.py', 'function', function, name + '.py'
    for caller, (module, symbol) in IMPORTS.items():
        source, target = caller + '.py', module + '.py'
        yield 'imports', source, 'dependency', module, None
        local = project and module in SOURCES
        if local:
            yield 'depends_on', source, 'module', target, None
        if local and not (edited and module == 'provider'):
            yield 'imports_symbol', source, 'function', symbol, target
            yield 'calls', caller, 'function', symbol, target
        else:
            yield 'calls', caller, 'call_target', symbol, None


def verify(db, scope, case, project, stats):
    initial, edited = case == 'initial', case == 'provider_edit'
    total = len(SOURCES)
    assert stats['total'] == total and stats['new_files'] == (total if initial else 0), stats
    assert stats['changed'] == int(edited) and stats['unchanged'] == (0 if initial else total - edited), stats
    with closing(sqlite3.connect(db)) as conn:
        assert not conn.execute('PRAGMA foreign_key_check').fetchone()
        for table in ('entities', 'relations'):
            assert not conn.execute(f'SELECT 1 FROM {table} WHERE scope_id IS NOT ?', (scope,)).fetchone()
        entities = dict(conn.execute('SELECT type,count(*) FROM entities GROUP BY type'))
        edges = Counter(conn.execute('''
            SELECT r.relation_type,s.name,t.type,t.name,owner.name FROM relations r
            JOIN entities s ON s.id=r.source_id JOIN entities t ON t.id=r.target_id
            LEFT JOIN relations d ON d.target_id=t.id AND d.relation_type='defines'
            LEFT JOIN entities owner ON owner.id=d.source_id
        '''))
    expected = Counter(expected_edges(project, edited))
    assert edges == expected, (case, 'unexpected', edges - expected, 'missing', expected - edges)
    relations = Counter(row[0] for row in edges.elements())
    cross_calls = sum(n for (kind, _, target, _, _), n in edges.items()
                      if kind == 'calls' and target == 'function')
    assert entities['function'] == entities['module'] == total, entities
    if project:
        impact = SOURCES if initial else AFFECTED if edited else ()
        assert sorted(stats['affected']) == sorted(name + '.py' for name in impact), stats
        assert stats['parsed_files'] == (total if initial else int(edited)), stats
        assert stats['removed'] == 0 and stats['dependencies'] == relations['depends_on'], stats
        assert stats['cross_file_calls'] == cross_calls, stats
    else:
        assert stats['skipped'] == 0, stats
    if case == 'unchanged':
        assert stats['entities'] == stats['relations'] == 0, stats
    return dict(entities=entities, relations=relations, cross_file_calls=cross_calls,
                dependencies=relations['depends_on'])


def benchmark(previous, new, root):
    folder = root / 'corpus'
    folder.mkdir()
    for name, data in SOURCES.items():
        (folder / f'{name}.py').write_bytes(data)
    provider = folder / 'provider.py'
    env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), MNEMOSYNE_HOME=str(root))
    engines = {'previous_file': previous, 'new_project': new}
    results = {case: {} for case in CASES}
    for i in range(REPEATS):
        for mode in (reversed(engines) if i % 2 else engines):
            native = engines[mode]
            project = mode == 'new_project'
            db = root / f'{mode}-{i}.db'
            provider.write_bytes(SOURCES['provider'])
            subprocess.check_output([native, 'graph', 'init', '--db-path', db], cwd=root, env=env, timeout=30)
            register = [native, 'project', 'register', folder, '--name', 'Bench', '--db-path', db]
            scope = json.loads(subprocess.check_output(register, cwd=root, env=env, timeout=30))['scope_id']
            flags = ['--project-graph'] if project else ['--scope-id', scope]
            command = [native, 'ingest', 'index', folder, '--code', *flags, '--db-path', db]
            for case in CASES:
                if case == 'provider_edit':
                    provider.write_bytes(SOURCES['provider'].replace(b'scale', b'shift'))
                start = perf_counter_ns()
                output = subprocess.check_output(command, cwd=root, env=env, timeout=30)
                ms = (perf_counter_ns() - start) / 1e6
                stats = json.loads(output)
                graph = verify(db, scope, case, project, stats)
                row = results[case].setdefault(mode, dict(stats=stats, graph=graph, samples_ms=[], db_bytes=[]))
                assert (stats, graph) == (row['stats'], row['graph']), (mode, case, stats)
                row['samples_ms'].append(ms)
                row['db_bytes'].append(db.stat().st_size)
    for result in results.values():
        for row in result.values():
            row['median_ms'] = median(row['samples_ms'])
        result['project_over_file'] = result['new_project']['median_ms'] / result['previous_file']['median_ms']
    return dict(platform=platform.platform(), sqlite=sqlite3.sqlite_version,
                executable_bytes={mode: path.stat().st_size for mode, path in engines.items()},
                corpus=dict(files=len(SOURCES), bytes=sum(map(len, SOURCES.values()))),
                repeats=REPEATS, method='Alternating fresh DB sequences, exact root registered before timing. '
                'Wall time includes CLI startup, index, JSON output and exit; excludes setup and SQL checks. '
                'Same-size provider rename breaks four imports; four indirect users are also affected. '
                'Previous file mode has no linker. Ratio is new project / previous file median time. '
                'db_bytes is the closed database size after each trial.', results=results)


if __name__ == '__main__':
    if len(sys.argv) != 3 or not __debug__:
        raise SystemExit('Usage: python scripts/bench/native_project_graph.py PREVIOUS_EXE NEW_EXE (assertions required)')
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(),
                                   Path(temp).resolve()), indent=2))
