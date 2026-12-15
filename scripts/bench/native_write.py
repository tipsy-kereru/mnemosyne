"""Fresh-process writes on identical disposable WAL graphs. Pass PACKAGED NATIVE."""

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

# The full app exposes single-record updates as a Python API, not a CLI verb.
UPDATE = '''
import json, os, sys
from mnemosyne.graph import Entity, KnowledgeGraph
r = json.load(sys.stdin)
kg = KnowledgeGraph(os.environ['BENCH_DB'])
e = kg.update_entity(Entity(r['id'], r['type'], r['name'], r['properties'], '', ''), source_content=r['source_content'])
kg.close()
print(json.dumps(dict(status='updated', kind='entity', id=e.id, version=e.version, scope_id=e.scope_id, source_channel=e.source_channel)))
'''


def workload():
    token = dict(source_id='bench', revision=1, source_version='1', content_hash='1',
                 extractor_version='1', ontology_version='1')
    observe = dict(token, action='observe', location='app://bench', kind='test', source_channel='test')
    nodes = [dict(id=str(i), name=f'노드 {i}', type='test') for i in range(100)]
    edges = [dict(id=f'e{i}', source_id=str(i), target_id=str(i + 1), relation_type='next') for i in range(99)]
    replace = dict(token, action='replace', job_id='replace', complete=True, entities=nodes,
                   relations=edges, checkpoint={'cursor': 1})
    auth = dict(approval_id='archive', actor='operator')
    yield 'update', dict(action='update', kind='entity', id='single', type='test', name='수정',
                         properties={}, source_content='update'), 'updated'
    yield 'observe', observe, 'observed'
    yield 'replace', replace, 'applied'
    yield 'replay', replace, 'duplicate'
    yield 'approve', dict(auth, action='approve', expected_generation=2,
                          change=dict(action='archive', target_kind='entity', target_id='0', scope_id=None)), 'approved'
    yield 'execute', dict(auth, action='execute', job_id='hide'), 'applied'
    second = dict(token, revision=2, source_version='2', content_hash='2')
    yield 'next_observe', {**observe, **second}, 'observed'
    yield 'delete', dict(second, action='delete', job_id='delete', checkpoint={'cursor': 2},
                         deletion={'kind': 'explicit'}), 'applied'


def digest(path, result, case):
    # Ignore timestamps and per-execution UUIDs, not versions, evidence, or request hashes.
    with closing(sqlite3.connect(path)) as db:
        assert db.execute('PRAGMA integrity_check').fetchone()[0] == 'ok'
        assert db.execute('SELECT writing FROM lifecycle_state').fetchone() == (0,)
        if case == 'execute':
            assert db.execute('SELECT record_id FROM lifecycle_changes').fetchone() == (result.pop('record_id'),)
        if case in ('replace', 'replay', 'execute', 'delete'):
            counts = db.execute('SELECT (SELECT count(*) FROM entities), (SELECT count(*) FROM relations)').fetchone()
            assert counts == {'execute': (100, 98), 'delete': (1, 0)}.get(case, (101, 99)), counts
        state = [result]
        for sql in (
            'SELECT generation,wiki_dirty FROM lifecycle_state',
            'SELECT id,type,name,properties,version,scope_id,source_channel,content_hash FROM entities ORDER BY id',
            'SELECT id,source_id,target_id,relation_type,properties,version,scope_id,source_channel FROM relations ORDER BY id',
            'SELECT entity_id,type,name,properties,version,change_type FROM entity_history ORDER BY id',
            'SELECT source_id,revision,applied_revision,applied_digest,state,checkpoint FROM lifecycle_sources',
            'SELECT source_id,revision,token,state FROM lifecycle_versions ORDER BY revision',
            'SELECT * FROM lifecycle_evidence ORDER BY source_id,revision,kind,target_id',
            'SELECT approval_id,actor,generation,change_json,consumed FROM lifecycle_approvals',
            'SELECT approval_id,action,target_kind,target_id,active,generation FROM lifecycle_changes',
            'SELECT job_id,request_digest FROM lifecycle_jobs ORDER BY job_id',
        ):
            state.append(db.execute(sql).fetchall())
        return hashlib.sha256(json.dumps(state, sort_keys=True).encode()).hexdigest()


def benchmark(packaged, native, root):
    from mnemosyne.graph import Entity, KnowledgeGraph, lifecycle

    seed = root / 'seed.db'
    with closing(KnowledgeGraph(str(seed))) as kg:
        kg.add_entity(Entity('single', 'test', 'single', {}, '', ''))
        assert kg.conn.execute('PRAGMA journal_mode').fetchone()[0] == 'wal'
    commands = {'packaged': [packaged], 'module': [sys.executable, '-m', 'mnemosyne'], 'native': [native]}
    env = dict(os.environ, PYTHONPATH=str(ROOT), PYTHONUTF8='1', PYTHONIOENCODING='utf-8',
               HOME=str(root), USERPROFILE=str(root))
    versions = {name: subprocess.check_output([*cmd, '--version'], env=env, cwd=root, timeout=30).decode().strip()
                for name, cmd in commands.items()}
    results = {}
    for offset in range(len(commands)):
        paths = {name: root / f'{name}-{offset}.db' for name in commands}
        for db in paths.values():
            shutil.copyfile(seed, db)
        for case, req, expected in workload():
            # The frozen Windows app can read pipes in the local code page.
            data = json.dumps(req, ensure_ascii=True).encode('ascii')
            order = list(commands)
            for name in order[offset:] + order[:offset]:
                db = paths[name]
                env['BENCH_DB'] = str(db)
                if case == 'update':
                    args = [native, 'graph', 'write', '-', '--db-path', db] if name == 'native' else [commands[name][0], '-c', UPDATE]
                else:
                    args = [*commands[name], 'lifecycle', 'apply', '-', '--db-path', db]
                start = perf_counter_ns()
                output = subprocess.check_output(args, input=data, cwd=root, env=env, timeout=30)
                elapsed = (perf_counter_ns() - start) / 1e6
                result = json.loads(output)
                assert result['status'] == expected, (name, case, result)
                value = digest(db, result, case)
                row = results.setdefault(case, dict(digest=value, samples_ms={k: [] for k in commands}))
                assert row['digest'] == value, (name, case, value, row['digest'])
                row['samples_ms'][name].append(elapsed)
    for row in results.values():
        row['median_ms'] = {k: median(v) for k, v in row['samples_ms'].items()}
    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                module_driver=getattr(lifecycle._native, 'SQLITE_DRIVER_FORMAT', None), versions=versions,
                executable_bytes={'packaged': packaged.stat().st_size, 'native': native.stat().st_size},
                method='Three rotated trials per CLI, fresh process per operation after --version. Wall time includes startup, stdin, commit, stdout and exit. Excludes digest checks. 100 entities and 99 relations, WAL. Update uses -c KnowledgeGraph.update_entity for Python paths.',
                results=results)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(temp)), indent=2))
