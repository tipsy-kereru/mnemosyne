"""Compare code extraction and offline indexing on disposable inputs. Pass NATIVE."""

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
from dataclasses import asdict
from pathlib import Path
from statistics import median
from time import perf_counter_ns
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

SOURCES = {
    'app.py': '''import math
from functools import cache
from .tools import scale

@cache
def score(value: float) -> float:
    """점수를 계산한다."""
    if value > 0 and math.isfinite(value):
        return math.sqrt(scale(value))
    return 0.0

class Report:
    def render(self, values):
        return [score(x) for x in values]
''',
    '계산/tools.py': '''from statistics import mean

def scale(value):
    return value * 2

def orbitalpha(values):
    return scale(mean(values))
''',
    'web/format.js': '''export const label = x => `이름: ${x}`;
export class Display { show(value) { return label(value); } }
''',
    'web/ui/Title.jsx': '''import {label} from '../format';
export function Title({name}) { return <h1>{label(name)}</h1>; }
''',
    'web/types.ts': '''export interface Item { name: string }
export function title(item: Item): string { return item.name.trim(); }
''',
    'web/ui/Card.tsx': '''import {Item, title} from '../types';
export const Card = (item: Item) => <div>{title(item)}</div>;
''',
    'lib/src/report.rs': '''use std::path::Path;
pub struct Report { path: String }
impl Report { pub fn file(&self) -> &Path { Path::new(&self.path) } }
''',
    'lib/summary.go': '''package summary
import "strings"
type Summary struct { Title string }
func (s Summary) Label() string { return strings.TrimSpace(s.Title) }
func Show(s Summary) string { return s.Label() }
''',
}


def warm_pass(extractor, folder, files, method):
    extractor.clear_cache()
    extractor.entities.clear()
    if method == 'extract_file_full':
        start = perf_counter_ns()
        results = [extractor.extract_file_full(p, 'project', 'bench') for p in files]
        elapsed = perf_counter_ns() - start
    else:
        start = perf_counter_ns()
        entities = extractor.extract_directory(folder, scope_id='project', source_channel='bench')
        elapsed = perf_counter_ns() - start
        results = extractor._cache.values()
        assert entities == [e for result in results for e in result.entities]
    return elapsed / 1e6, {result.file_path: asdict(result) for result in results}


def warm_pairs(folder, files, results):
    from mnemosyne.graph import lifecycle
    from mnemosyne.extraction.deterministic.code_parser import TreeSitterExtractor

    core = lifecycle._native
    if getattr(core, 'GRAPH_CODE_FORMAT', None) != 1:
        raise SystemExit('Install the GRAPH_CODE_FORMAT=1 wheel before benchmarking')
    expected = None
    try:
        engines = {'python': None, 'rust_wheel': core}
        extractors = {}
        for name, engine in engines.items():
            lifecycle._native = engine
            extractors[name] = TreeSitterExtractor()
        for method in ('extract_file_full', 'extract_directory'):
            samples = {name: [] for name in engines}
            for i in range(9):
                for name in (reversed(engines) if i % 2 else engines):
                    lifecycle._native = engines[name]
                    ms, state = warm_pass(extractors[name], folder, files, method)
                    if expected is None:
                        expected = state
                        assert state.keys() == {str(p) for p in files}
                        for p in files:
                            row = state[str(p)]
                            assert row['entities'] and row['extraction_method'] == 'tree-sitter', p
                            assert row['content_hash'] == hashlib.sha256(f'{p}|'.encode() + p.read_bytes()).hexdigest()
                    assert state == expected, (name, method, [p for p in expected if state.get(p) != expected[p]])
                    if i:
                        samples[name].append(ms)
            results[method] = dict(samples_ms=samples)
    finally:
        lifecycle._native = core
    return expected


def verify(db, case, stats):
    total = len(SOURCES)
    initial, changed = case == 'initial', case == 'changed'
    with closing(sqlite3.connect(db)) as conn:
        assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        assert not conn.execute('PRAGMA foreign_key_check').fetchall()
        assert conn.execute('SELECT writing FROM lifecycle_state').fetchone() == (0,)
        assert conn.execute("SELECT count(*), sum(revision=2) FROM lifecycle_sources WHERE state='applied' "
                            'AND revision=applied_revision').fetchone() == (total, changed)
        assert conn.execute('SELECT count(*) FROM lifecycle_versions').fetchone() == (total + changed,)
        assert not conn.execute('SELECT 1 FROM lifecycle_evidence e JOIN lifecycle_sources s USING(source_id) '
                                'WHERE e.active != (e.revision=s.applied_revision)').fetchone()
        # Count the evidence written this pass, not the cumulative graph size.
        written = dict(conn.execute('SELECT kind,count(*) FROM lifecycle_evidence WHERE revision=? GROUP BY kind',
                                    (1 if initial else 2,)))
        assert stats == dict(total=total, new_files=total if initial else 0, changed=int(changed),
                             unchanged=0 if initial else total - changed, skipped=0,
                             entities=written.get('entity', 0), relations=written.get('relation', 0)), (case, stats)
        if initial or changed:
            assert stats['entities'] > 0 and stats['relations'] > 0
        for kind, table in [('entity', 'entities'), ('relation', 'relations')]:
            active = conn.execute('SELECT target_id FROM lifecycle_evidence WHERE kind=? AND active=1', (kind,))
            assert set(active) == set(conn.execute(f'SELECT id FROM {table}'))
        for token, present in [('orbitalpha', not changed), ('orbitomega', changed)]:
            hits = set(conn.execute('SELECT rowid FROM entity_fts WHERE entity_fts MATCH ?', (token,)))
            names = set(conn.execute('SELECT rowid FROM entities WHERE instr(name,?)', (token,)))
            assert bool(hits) == bool(names) == present and names <= hits, (case, token, hits, names)

        # Clocks vary between launches. Include inactive evidence and all projected identities.
        state = [conn.execute(sql).fetchall() for sql in (
            'SELECT generation,wiki_dirty FROM lifecycle_state',
            'SELECT source_id,location,kind,scope_id,source_channel,revision,applied_revision,applied_digest,'
            'content_hash,state,checkpoint FROM lifecycle_sources ORDER BY source_id',
            'SELECT source_id,revision,token,state FROM lifecycle_versions ORDER BY source_id,revision',
            'SELECT * FROM lifecycle_evidence ORDER BY source_id,revision,kind,target_id',
            'SELECT id,type,name,properties,version,scope_id,source_channel FROM entities ORDER BY id',
            'SELECT id,source_id,target_id,relation_type,properties,version,scope_id,source_channel FROM relations ORDER BY id',
        )]
        return hashlib.sha256(json.dumps(state).encode()).hexdigest()


def process(args, root):
    start = perf_counter_ns()
    output = subprocess.check_output(args, cwd=root, timeout=30)
    elapsed = perf_counter_ns() - start
    return elapsed / 1e6, json.loads(output)


def benchmark(native, root):
    from mnemosyne.graph import KnowledgeGraph

    folder = root / 'corpus'
    files = []
    size = 0
    for name, text in SOURCES.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        size += path.write_bytes(text.encode())
        files.append(path)
    results = {}
    parsed = warm_pairs(folder, files, results)
    counts = {key: sum(len(row[key]) for row in parsed.values()) for key in ('entities', 'imports', 'calls')}
    assert all(counts.values())
    expected = [dict(e, scope_id=None, source_channel='cli') for p in sorted(parsed) for e in parsed[p]['entities']]
    # Both Python launches include the same imports. Only the engine selection differs.
    prefix = 'from mnemosyne.graph import lifecycle; '
    entry = '; from mnemosyne.cli import main; main()'
    extract = {
        'python': [sys.executable, '-c', prefix + 'lifecycle._native=None' + entry],
        'rust_wheel': [sys.executable, '-c', prefix + 'assert lifecycle._native.GRAPH_CODE_FORMAT == 1' + entry],
        'native': [native],
    }
    samples = {name: [] for name in extract}
    order = list(extract)
    for i in range(3):
        for name in order[i:] + order[:i]:
            args = [*extract[name], 'ingest', 'extract', folder]
            if name != 'native':
                args.extend(['--format', 'json'])
            ms, entities = process(args, root)
            # Filesystem enumeration order is unspecified; keep each file's AST order.
            assert sorted(entities, key=lambda e: e['file_path']) == expected, name
            samples[name].append(ms)
    results['cli_extract'] = dict(samples_ms=samples)

    seed = root / 'seed.db'
    with closing(KnowledgeGraph(str(seed))) as kg:
        assert kg.conn.execute('PRAGMA journal_mode').fetchone()[0] == 'wal'
    edited = folder / '계산/tools.py'
    original = edited.read_bytes()
    index = {'rust_wheel': [sys.executable, '-m', 'mnemosyne'], 'native': [native]}
    for i in range(3):
        for name in (reversed(index) if i % 2 else index):
            db = root / f'{name}-{i}.db'
            shutil.copyfile(seed, db)
            edited.write_bytes(original)
            args = [*index[name], 'ingest', 'index', folder, '--code', '--db-path', db]
            for case in ('initial', 'unchanged', 'changed'):
                if case == 'changed':
                    edited.write_bytes(original.replace(b'orbitalpha', b'orbitomega'))
                ms, stats = process(args, root)
                digest = verify(db, case, stats)
                row = results.setdefault('index_' + case, dict(stats=stats, digest=digest, samples_ms={}))
                assert (stats, digest) == (row['stats'], row['digest']), (name, case)
                if case == 'unchanged':
                    assert digest == results['index_initial']['digest']
                row['samples_ms'].setdefault(name, []).append(ms)
    for row in results.values():
        row['median_ms'] = {k: median(v) for k, v in row['samples_ms'].items()}
    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                executable_bytes={'native': native.stat().st_size}, corpus=dict(files=len(files), bytes=size, **counts),
                methods=dict(warm='Eight alternating Python Tree-sitter / Rust wheel pairs after one discarded pair. '
                             'Uncached reads and parsing of known files vs discovery plus parsing. Full ParseResult parity.',
                             cli_extract='Three rotated fresh launches: Python CLI main via -c with lifecycle._native=None '
                             'or wheel, vs standalone ingest extract. Compare JSON entities in per-file order.',
                             index='Three alternating fresh-process sequences: python -m mnemosyne and standalone '
                             'ingest index --code both use Rust. Empty WAL copy, unchanged, then one same-size rename. '
                             'Includes startup, DB, JSON output and exit; excludes setup and graph/evidence/FTS checks.'),
                results=results)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp, patch.dict(
        os.environ, HOME=temp, USERPROFILE=temp, MNEMOSYNE_HOME=temp, PYTHONPATH=str(ROOT),
        PYTHONUTF8='1', PYTHONIOENCODING='utf-8', PYTHON_DOTENV_DISABLED='1',
    ):
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(temp).resolve()), indent=2))
