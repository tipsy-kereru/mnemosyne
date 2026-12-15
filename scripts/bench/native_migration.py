"""Compare verified backups and legacy upgrades on identical copies. Pass PACKAGED NATIVE."""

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


def application(path, case, wheel):
    from contextlib import closing
    import sqlite3
    from mnemosyne.graph import KnowledgeGraph, lifecycle

    if case != 'backup':
        with closing(KnowledgeGraph(str(path))) as kg:
            return kg.lifecycle_backup_path
    with closing(sqlite3.connect(path)) as conn:
        if not wheel:
            return lifecycle.prepare_lifecycle_backup(conn, path)
        cache = lifecycle._native.install_sqlite_driver(conn)
        try:
            return lifecycle._native.backup_graph(conn)
        finally:
            del cache


def fingerprint(path, migrated):
    from scripts.smoke_native import schema

    assert path.is_file(), path
    with closing(sqlite3.connect(path)) as conn:
        assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        tables = schema(conn)
        assert ('lifecycle_state' in tables) == migrated
        if migrated:
            assert conn.execute('SELECT * FROM lifecycle_state').fetchall() == [(1, 0, 0, 0)]
            assert conn.execute("SELECT count(*) FROM entity_fts WHERE entity_fts MATCH '기록'").fetchone() == (1000,)
        else:
            assert [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")] == ['entities', 'notes', 'relations']
        digest = hashlib.sha256(json.dumps(tables, sort_keys=True).encode())
        for table in ('entities', 'relations', 'notes'):
            for row in conn.execute(f'SELECT * FROM {table} ORDER BY rowid'):
                digest.update(json.dumps(row).encode())
        return digest.hexdigest()


def benchmark(packaged, native, root):
    from mnemosyne.graph import lifecycle
    from scripts.smoke_native import seed_legacy

    core = lifecycle._native
    if getattr(core, 'GRAPH_MIGRATION_FORMAT', None) != 1:
        raise SystemExit('Install the graph migration wheel before comparing engines')
    seed = root / 'seed.db'
    with closing(sqlite3.connect(seed)) as conn:
        seed_legacy(conn, 1000)
    original = fingerprint(seed, False)
    env = dict(os.environ, PYTHONPATH=str(ROOT), PYTHONUTF8='1', HOME=str(root), USERPROFILE=str(root))
    commands = {'packaged': packaged, 'module': sys.executable, 'native': native}
    versions = {name: subprocess.check_output([cmd, '--version'], cwd=root, env=env, timeout=30).decode().strip()
                for name, cmd in commands.items()}
    code = inspect.getsource(application) + '''
import json, sys
print(json.dumps(application(sys.argv[1], sys.argv[2], sys.argv[3] == 'module')))
'''
    samples = {}
    upgraded = None

    def trial(mode, index, fresh):
        nonlocal upgraded
        db = root / f'{mode}-{index}.db'
        shutil.copyfile(seed, db)
        for case in ('backup', 'migrate', 'reopen'):
            if fresh:
                args = [commands[mode]]
                if mode == 'native':
                    args.extend(['graph', 'backup' if case == 'backup' else 'migrate', '--db-path', db])
                else:
                    args.extend(['-c', code, db, case, mode])
                start = perf_counter_ns()
                output = subprocess.check_output(args, cwd=root, env=env, timeout=30)
                elapsed = (perf_counter_ns() - start) / 1e6
                result = json.loads(output)
                if mode == 'native':
                    assert result['status'] == {'backup': 'backed_up', 'migrate': 'migrated', 'reopen': 'current'}[case]
                    result = result['backup_path']
            else:
                start = perf_counter_ns()
                result = application(db, case, mode == 'rust_wheel')
                elapsed = (perf_counter_ns() - start) / 1e6
            if case == 'reopen':
                assert result is None and len(list(root.glob(db.name + '.*.bak'))) == 2
            else:
                assert fingerprint(Path(result), False) == original
            digest = fingerprint(db, case != 'backup')
            if case == 'backup':
                assert digest == original
            else:
                upgraded = upgraded or digest
                assert upgraded == digest, (case, mode, digest, upgraded)
            if fresh or index:
                samples.setdefault(case, {}).setdefault(mode, []).append(elapsed)

    for i in range(3):
        order = list(commands)
        for mode in order[i:] + order[:i]:
            trial(mode, i, True)
    try:
        for i in range(7):
            order = [('python', None), ('rust_wheel', core)]
            for mode, engine in (reversed(order) if i % 2 else order):
                lifecycle._native = engine
                trial(mode, i, False)
    finally:
        lifecycle._native = core
    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                versions=versions, executable_bytes={'packaged': packaged.stat().st_size, 'native': native.stat().st_size},
                seed_bytes=seed.stat().st_size, legacy_sha256=original, migrated_sha256=upgraded,
                method='1000 entities, 999 edges, 1 note; closed WAL seed per trial. Three rotated process runs after --version (module uses wheel). Six alternating in-process pairs after warm-up. Migration includes automatic backup. Reopen: native migrate on current DB vs application open/close. Application opens also initialize auxiliary schemas. Excludes fixture copy and independent verification.',
                results={case: dict(samples_ms=row, median_ms={k: median(v) for k, v in row.items()})
                         for case, row in samples.items()})


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(temp).resolve()), indent=2))
