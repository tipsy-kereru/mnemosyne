"""Compare project and scope operations on disposable graph copies. Pass PACKAGED NATIVE."""

import hashlib
import inspect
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


def operation(kg, case, project, parent, branch):
    import hashlib
    from functools import partial

    scopes = kg.scope_manager
    if case == 'register':
        key = hashlib.sha256(project.encode()).hexdigest()
        return partial(kg.register_project, key, 'New', project, 'research', {'batch': 1})
    if case == 'create_topic':
        return partial(scopes.create_scope, 'topic', 'New topic', parent, 'manual', {'batch': 1})
    if case == 'descendants':
        return partial(scopes.get_descendants, parent)
    if case == 'list_projects':
        return kg.list_projects
    if case == 'cascade':
        return partial(scopes.delete_scope, branch, cascade=True)
    raise ValueError(case)


def registry(conn):
    conn.row_factory = sqlite3.Row
    scopes = {r['id']: dict(r, metadata=json.loads(r['metadata'])) for r in conn.execute('SELECT * FROM scopes')}
    projects = {r['project_hash']: dict(r, metadata=json.loads(r['metadata'])) for r in conn.execute('SELECT * FROM projects')}
    return scopes, projects


def verify(db, results, initial, project, parent, branch_ids):
    with closing(sqlite3.connect(db)) as conn:
        assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        assert not conn.execute('PRAGMA foreign_key_check').fetchall()
        leaf = None if 'cascade' in results else branch_ids[-1]
        assert dict(conn.execute('SELECT id,scope_id FROM entities')) == {'direct': parent, 'nested': leaf}
        assert conn.execute('SELECT id,scope_id FROM relations').fetchall() == [('edge', leaf)]
        scopes, projects = registry(conn)

    # Bind generated IDs and timestamps to the actual rows, not to another trial's UUIDs or clock.
    seeded, registered = initial
    new_id = results['register']
    assert new_id and new_id not in seeded
    new_scope = scopes.pop(new_id)
    assert new_scope.pop('created_at')
    assert new_scope == dict(id=new_id, parent_id=None, scope_type='project', name='New',
                             source_channel='auto-detect', metadata={'batch': 1})
    key = hashlib.sha256(project.encode()).hexdigest()
    if 'list_projects' in results:
        listed = results['list_projects']
        assert len(listed) == len(projects)
        for row in listed:
            if isinstance(row['metadata'], str):
                row['metadata'] = json.loads(row['metadata'])
            expected = projects[row['project_hash']]
            assert row == dict(expected, entity_count=int(expected['scope_id'] == parent))
        assert {r['project_hash'] for r in listed} == projects.keys()
    new_project = projects.pop(key)
    assert new_project.pop('created_at') and new_project.pop('updated_at')
    assert new_project == dict(project_hash=key, project_name='New', project_path=project,
                               scope_id=new_id, domain='research', metadata={'batch': 1})
    assert projects == registered

    topic = results['create_topic']
    assert topic['id'] and topic['id'] not in seeded and topic['created_at']
    assert topic == dict(id=topic['id'], created_at=topic['created_at'], parent_id=parent, scope_type='topic',
                         name='New topic', source_channel='manual', metadata={'batch': 1})
    expected = {**seeded, topic['id']: topic}
    descendants = results['descendants']
    assert len(descendants) == len(expected) - 1
    assert {s['id']: s for s in descendants} == {k: v for k, v in expected.items() if k != parent}
    if 'cascade' in results:
        assert results['cascade'] is True
        for scope_id in branch_ids:
            del expected[scope_id]
    assert scopes == expected


def benchmark(packaged, native, root):
    from mnemosyne.graph import Entity, KnowledgeGraph, Relation, lifecycle

    core = lifecycle._native
    if getattr(core, 'GRAPH_REGISTRY_FORMAT', None) != 1:
        raise SystemExit('Install the graph registry wheel before comparing engines')
    seed = root / 'seed.db'
    (root / 'Seed').mkdir()
    (root / 'New').mkdir()
    project = str((root / 'New').resolve())
    with closing(KnowledgeGraph(str(seed))) as kg:
        path = str((root / 'Seed').resolve())
        parent = kg.register_project(hashlib.sha256(path.encode()).hexdigest(), 'Seed', path)
        create = kg.scope_manager.create_scope
        for i in range(8):
            ids = [create('topic', f'Topic {i}', parent).id]
            for j in range(8):
                ids.append(create('session', f'Session {i}-{j}', ids[-1], metadata={'depth': j + 1}).id)
            if i == 0:
                branch_ids = ids
        kg.add_entity(Entity('direct', 'test', 'Direct', {}, '', ''), scope_id=parent)
        kg.add_entity(Entity('nested', 'test', 'Nested', {}, '', ''), scope_id=branch_ids[-1])
        kg.add_relation(Relation('edge', 'direct', 'nested', 'links', {}, ''), scope_id=branch_ids[-1])
        initial = registry(kg.conn)
        assert len(initial[0]) == 73 and len(initial[1]) == 1

    env = dict(os.environ, PYTHONPATH=str(ROOT), PYTHONUTF8='1', PYTHONIOENCODING='utf-8',
               HOME=str(root), USERPROFILE=str(root))
    commands = {'packaged': packaged, 'module': sys.executable, 'native': native}
    versions = {name: subprocess.check_output([cmd, '--version'], cwd=root, env=env, timeout=30).decode().strip()
                for name, cmd in commands.items()}
    code = inspect.getsource(operation) + '''
import json, sys
from contextlib import closing
from mnemosyne.graph import KnowledgeGraph, lifecycle
if sys.argv[2] == 'module' and getattr(lifecycle._native, 'GRAPH_REGISTRY_FORMAT', None) != 1:
    raise SystemExit('Module process did not load the registry wheel')
with closing(KnowledgeGraph(sys.argv[1])) as kg:
    result = operation(kg, *sys.argv[3:])()
print(json.dumps(result, default=vars))
'''
    cli = {
        'register': ['project', 'register', project, '--name', 'New', '--domain', 'research', '--metadata', '{"batch":1}'],
        'create_topic': ['scope', 'create', 'topic', 'New topic', '--parent-id', parent, '--source-channel', 'manual', '--metadata', '{"batch":1}'],
        'descendants': ['scope', 'descendants', parent],
    }
    samples = {}

    def record(case, mode, elapsed):
        samples.setdefault(case, {}).setdefault(mode, []).append(elapsed / 1e6)

    for i in range(3):
        order = list(commands)
        for mode in order[i:] + order[:i]:
            db = root / f'{mode}-{i}.db'
            shutil.copyfile(seed, db)
            results = {}
            for case, flags in cli.items():
                args = ([native, *flags, '--db-path', db] if mode == 'native' else
                        [commands[mode], '-c', code, db, mode, case, project, parent, branch_ids[0]])
                start = perf_counter_ns()
                output = subprocess.check_output(args, cwd=root, env=env, timeout=30)
                record(case, mode, perf_counter_ns() - start)
                value = json.loads(output)
                results[case] = value['scope_id'] if mode == 'native' and case == 'register' else value
            verify(db, results, initial, project, parent, branch_ids)

    try:
        for i in range(7):
            order = [('python', None), ('rust_wheel', core)]
            for mode, engine in (reversed(order) if i % 2 else order):
                lifecycle._native = engine
                db = root / f'{mode}-{i}.db'
                shutil.copyfile(seed, db)
                results = {}
                with closing(KnowledgeGraph(str(db))) as kg:
                    for case in (*cli, 'list_projects', 'cascade'):
                        call = operation(kg, case, project, parent, branch_ids[0])
                        start = perf_counter_ns()
                        value = call()
                        elapsed = perf_counter_ns() - start
                        if i:
                            record(case, mode, elapsed)
                        results[case] = value
                results['create_topic'] = vars(results['create_topic'])
                results['descendants'] = [vars(s) for s in results['descendants']]
                verify(db, results, initial, project, parent, branch_ids)
    finally:
        lifecycle._native = core

    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                versions=versions, executable_bytes={'packaged': packaged.stat().st_size, 'native': native.stat().st_size},
                seed_bytes=seed.stat().st_size,
                method='One WAL copy per sequence: 1 project, 8 topics each with 8 nested sessions, 2 entities, 1 relation. Register another project, create a topic under the seed project, read 73 descendants. Three rotated fresh-process trials after --version (packaged and module -c with module using wheel, native CLI); includes startup, DB open/close, JSON output and exit. Six alternating in-process pairs after one discarded pair, timing KG calls only; also list two projects and cascade a 9-scope branch. Excludes fixture setup and result/DB verification.',
                results={case: dict(samples_ms=row, median_ms={k: median(v) for k, v in row.items()})
                         for case, row in samples.items()})


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(temp).resolve()), indent=2))
