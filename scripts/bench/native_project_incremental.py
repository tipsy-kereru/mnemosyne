"""Compare two native --project-graph builds. Pass PREVIOUS_EXE NEW_EXE."""

import json
import os
import platform
import shutil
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
FANOUT = 4
ORIGINAL = b'def scale(x): return x * 2\n'
BODY = ORIGINAL.replace(b'2', b'7')
RENAMED = BODY.replace(b'scale', b'shift')
CASES = {'initial': ORIGINAL, 'unchanged': ORIGINAL, 'body_edit': BODY, 'rename': RENAMED}


def corpus(folder, pairs):
    folder.mkdir(parents=True)
    sources = {'provider': ORIGINAL, 'other': b'def scale(x): return x * 3\n',
               'outside': b'from external import scale\ndef outside(x): return scale(x)\n'}
    affected = {'provider.py'}
    for i in range(pairs):
        worker, view = f'worker{i}', f'view{i}'
        module = 'provider' if i < FANOUT else 'other'
        sources[worker] = f'from {module} import scale\ndef {worker}(x): return scale(x)\n'.encode()
        sources[view] = f'from {worker} import {worker}\ndef {view}(x): return {worker}(x)\n'.encode()
        if i < FANOUT:
            affected.update((worker + '.py', view + '.py'))
    for name, data in sources.items():
        (folder / f'{name}.py').write_bytes(data)
    return {name + '.py' for name in sources}, affected, sum(map(len, sources.values()))


def snapshot(db, scope, before):
    with closing(sqlite3.connect(db)) as conn:
        assert not conn.execute('PRAGMA foreign_key_check').fetchone()
        (sid, revision, applied, state, owner), = conn.execute('''
            SELECT source_id,revision,applied_revision,state,scope_id FROM lifecycle_sources
        ''')
        assert (applied, state, owner) == (revision, 'applied', scope)
        history, = conn.execute('SELECT count(*) FROM entity_history').fetchone()
        counts = dict(conn.execute('SELECT kind,count(*) FROM lifecycle_evidence GROUP BY kind'))
        active = {(kind, target): (rev, payload) for kind, target, rev, payload in conn.execute('''
            SELECT kind,target_id,revision,payload FROM lifecycle_evidence WHERE active=1
        ''')}
        inactive, = conn.execute('SELECT count(*) FROM lifecycle_evidence WHERE active=0').fetchone()
        assert len(active) + inactive == sum(counts.values())
        revisions = Counter(rev for rev, _ in active.values())
        graph = {}
        types = {'entity': Counter(), 'relation': Counter()}
        for kind, query in (
            ('entity', 'SELECT id,type,scope_id,properties,name,source_channel,content_hash FROM entities'),
            ('relation', 'SELECT id,relation_type,scope_id,properties,source_id,target_id,source_channel FROM relations'),
        ):
            for target, label, owner, props, *fields in conn.execute(query):
                assert owner == scope
                key = kind, target
                rev, payload = active.pop(key)
                props = json.loads(props)
                provenance, = props['evidence']
                assert provenance['source_id'] == sid and provenance.pop('revision') == rev
                graph[key] = (label, owner, fields, props, json.loads(payload))
                types[kind][label] += 1
        assert not active
        cross, = conn.execute('''
            SELECT count(*) FROM relations r JOIN entities t ON r.target_id=t.id
            WHERE r.relation_type='calls' AND t.type='function'
        ''').fetchone()
    written = sum(counts.values()) - before['evidence_rows']
    sql = dict(revision=revision, entities=types['entity'], relations=types['relation'],
               cross_file_calls=cross, active_by_revision=revisions, evidence_rows=sum(counts.values()),
               written=written, inactive=inactive, retired=inactive - before['inactive'],
               entity_history=history, history_added=history - before['entity_history'])
    return graph, sql


def verify(case, new, files, affected, stats, sql):
    initial = case in ('initial', 'rebuild')
    edit = case in ('body_edit', 'rename')
    renamed = case in ('rename', 'rebuild')
    total = len(files)
    parsed = total if initial else int(edit)
    assert stats['total'] == total and stats['new_files'] == (total if initial else 0), stats
    assert stats['parsed_files'] == parsed and stats['unchanged'] == total - parsed, stats
    assert stats['changed'] == int(edit) and stats['removed'] == stats['skipped'] == 0, stats
    impact = files if initial else affected if edit else ()
    assert sorted(stats['affected']) == sorted(impact), stats
    assert sql['revision'] == {'body_edit': 2, 'rename': 3}.get(case, 1), sql
    assert sql['entities']['function'] == sql['entities']['module'] == total, sql
    assert stats['dependencies'] == sql['relations']['depends_on'] == total - 3, sql
    assert stats['cross_file_calls'] == sql['cross_file_calls'] == total - 3 - FANOUT * renamed, sql
    assert stats['entities'] + stats['relations'] == sql['written'], (stats, sql)
    if new:
        relinked = stats.get('fact_writes', parsed) + FANOUT * (case == 'rename')
        assert stats['relinked_files'] == relinked, stats
        assert stats['retired'] == sql['retired'], (stats, sql)
        if case == 'rename':
            # New definition and four unresolved calls replace the old definition, calls and imports.
            assert stats['entities'] == stats['relations'] == FANOUT + 1, stats
            assert sql['retired'] == 2 * (FANOUT + 1) and sql['history_added'] == FANOUT + 2, sql
    if case == 'unchanged' or (new and case == 'body_edit'):
        assert sql['written'] == sql['retired'] == sql['history_added'] == 0, sql


def benchmark(engines, root, pairs):
    folder = root / 'corpus'
    files, affected, size = corpus(folder, pairs)
    env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), MNEMOSYNE_HOME=str(root))

    def invoke(*args):
        return subprocess.check_output(args, cwd=root, env=env, timeout=30)

    seed = root / 'seed.db'
    invoke(engines['previous'], 'graph', 'init', '--db-path', seed)
    scope = json.loads(invoke(engines['previous'], 'project', 'register', folder, '--name', 'Bench',
                              '--db-path', seed))['scope_id']
    reference = {}

    def index(mode, db, case, before):
        command = (engines[mode], 'ingest', 'index', folder, '--code', '--project-graph', '--db-path', db)
        old_size = db.stat().st_size
        start = perf_counter_ns()
        output = invoke(*command)
        ms = (perf_counter_ns() - start) / 1e6
        stats = json.loads(output)
        graph, sql = snapshot(db, scope, before)
        verify(case, mode == 'new', files, affected, stats, sql)
        # A body-only edit changes the source revision but not the graph or active payloads.
        expected = reference.setdefault(case in ('rename', 'rebuild'), graph)
        assert graph == expected, (mode, case, 'graph or active evidence mismatch',
                                   next(key for key in graph.keys() | expected.keys()
                                        if graph.get(key) != expected.get(key)))
        stats['affected'] = len(stats['affected'])
        current = db.stat().st_size
        return dict(stats=stats, sql=sql), ms, current, current - old_size

    results = {case: {} for case in CASES}
    upgrade = root / 'upgrade.db'
    for trial in range(REPEATS):
        for mode in (reversed(engines) if trial % 2 else engines):
            db = root / f'{mode}-{trial}.db'
            shutil.copyfile(seed, db)
            before = Counter()
            for case, source in CASES.items():
                if case != 'unchanged':
                    (folder / 'provider.py').write_bytes(source)
                data, ms, current, growth = index(mode, db, case, before)
                before = data['sql']
                row = results[case].setdefault(mode, dict(**data, samples_ms=[], db_bytes=[], growth_bytes=[]))
                assert data['stats'] == row['stats'] and before == row['sql'], (mode, case, data)
                row['samples_ms'].append(ms)
                row['db_bytes'].append(current)
                row['growth_bytes'].append(growth)
                if trial == 0 and mode == 'previous' and case == 'body_edit':
                    shutil.copyfile(db, upgrade)
    for result in results.values():
        for row in result.values():
            row['median_ms'] = median(row['samples_ms'])
        result['new_over_previous'] = result['new']['median_ms'] / result['previous']['median_ms']

    # The last timed sequence leaves the renamed provider in place for both independent checks.
    upgraded, _, _, _ = index('new', upgrade, 'rename', results['body_edit']['previous']['sql'])
    # A previous full writer must retire every active revision, even if only a subset was last edited.
    (folder / 'provider.py').write_bytes(ORIGINAL)
    invoke(engines['previous'], 'ingest', 'index', folder, '--code', '--project-graph', '--db-path', upgrade)
    restored, restored_sql = snapshot(upgrade, scope, upgraded['sql'])
    assert restored == reference[False] and restored_sql['revision'] == 4
    (folder / 'provider.py').write_bytes(RENAMED)
    clean = root / 'clean.db'
    shutil.copyfile(seed, clean)
    rebuilt, _, _, _ = index('new', clean, 'rebuild', Counter())
    return dict(language='Python', files=len(files), bytes=size, direct_users=FANOUT, indirect_users=FANOUT,
                seed_bytes=seed.stat().st_size, results=results, upgrade_rename=upgraded,
                previous_writer_restore=restored_sql, clean_rebuild=rebuilt)


if __name__ == '__main__':
    if len(sys.argv) != 3 or not __debug__:
        raise SystemExit('Usage: python scripts/bench/native_project_incremental.py PREVIOUS_EXE NEW_EXE (assertions required)')
    engines = {'previous': Path(sys.argv[1]).resolve(), 'new': Path(sys.argv[2]).resolve()}
    with tempfile.TemporaryDirectory() as temp:
        projects = [benchmark(engines, Path(temp).resolve() / str(pairs), pairs) for pairs in (8, 56)]
    print(json.dumps(dict(platform=platform.platform(), sqlite=sqlite3.sqlite_version, repeats=REPEATS,
                          executable_bytes={mode: path.stat().st_size for mode, path in engines.items()},
                          method='Alternating --code --project-graph sequences on closed copies of one registered '
                          'seed per project. Wall ms include process startup through exit, not setup or SQL. '
                          'Provider scale(x): x*2 -> unchanged -> x*7 -> shift(x): x*7, constant file size. '
                          'Other pairs use a second scale; one external import stays unresolved. Affected is a count. '
                          'Growth is closed DB bytes since the preceding step. Ratios are new / previous medians. '
                          'All projected rows and active evidence compared by ID excluding timestamps, graph version '
                          'and provenance revision. Upgrade and clean rebuild checks excluded from timing samples.',
                          projects=projects), indent=2))
