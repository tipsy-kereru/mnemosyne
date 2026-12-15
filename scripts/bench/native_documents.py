"""Compare model-free document indexing on disposable graphs. Pass PACKAGED NATIVE."""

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
from contextlib import closing, nullcontext
from pathlib import Path
from statistics import median
from time import perf_counter_ns

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

# The previous frozen app has the Python graph API but not the document command.
PACKAGED = '''
import json, sys
from contextlib import closing
from pathlib import Path
from mnemosyne.graph import KnowledgeGraph, lifecycle
lifecycle._native = None
exec(sys.stdin.buffer.read())
with closing(KnowledgeGraph(sys.argv[1])) as kg:
    result = index_documents(kg, Path(sys.argv[2]))
print(json.dumps(result))
'''

# Compare the shipped ingestion primitives too, independently of the new indexing command.
PREPROCESS = r'''
import hashlib, json, sys
from pathlib import Path
from statistics import median
from time import perf_counter_ns
from mnemosyne.ingest.ingester import Ingester
from mnemosyne.ingest.llm_extractor import LLMExtractor
from mnemosyne.extraction.longdoc.tree_indexer import split_markdown
from mnemosyne.graph import lifecycle

root = Path(sys.argv[1])
engine = sys.argv[2]
if engine == 'packaged':
    def discover():
        return Ingester._iter_files(root)
    def inputs(path):
        return Ingester._hash_file(path), path.read_text(encoding='utf-8')
else:
    from mnemosyne.ingest.documents import snapshot, collect_files, document_core
    if engine == 'python':
        lifecycle._native = None
    assert (document_core() is not None) == (engine == 'rust_wheel')
    def discover():
        return collect_files(root, {'.md'})
    def inputs(path):
        digest, data = snapshot(path)
        return digest, data.decode('utf-8').replace('\r\n', '\n').replace('\r', '\n')

trials = {k: [] for k in ('collect_read_hash', 'atx_split', 'llm_chunk', 'combined')}
for i in range(9):
    t = perf_counter_ns()
    rows = [(p.name, *inputs(p)) for p in discover()]
    t1 = perf_counter_ns()
    sections = [split_markdown(text) for _, _, text in rows]
    t2 = perf_counter_ns()
    chunks = [LLMExtractor._chunk(text, 3000) for _, _, text in rows]
    t3 = perf_counter_ns()
    if i:
        for values, ns in zip(trials.values(), (t1-t, t2-t1, t3-t2, t3-t)):
            values.append(ns / 1e6)
state = sorted((name, digest, [vars(s) for s in sec], parts)
               for (name, digest, _), sec, parts in zip(rows, sections, chunks))
print(json.dumps(dict(files=len(rows), sections=sum(map(len, sections)), chunks=sum(map(len, chunks)),
    digest=hashlib.sha256(json.dumps(state, sort_keys=True, ensure_ascii=False).encode()).hexdigest(),
    median_ms={k: median(v) for k, v in trials.items()}, samples_ms=trials)))
'''


def preprocessing(packaged, root, env):
    folder = root / 'preprocess'
    size = 0
    for i in range(32):
        part = folder / f'part-{i % 4}'
        part.mkdir(parents=True, exist_ok=True)
        line = f'로컬 문서 {i} tests on text and tokens for indexing.\r\n'
        data = ''.join(f'## 단락 {j}\r\n' + line * 12 + '\r\n' for j in range(16)).encode()
        size += (part / f'file-{i:02}.md').write_bytes(data)
    results = {}
    for mode in ('packaged', 'python', 'rust_wheel'):
        cmd = packaged if mode == 'packaged' else sys.executable
        results[mode] = json.loads(subprocess.check_output(
            [cmd, '-c', PREPROCESS, folder, mode], cwd=root, env=env, timeout=20))
    assert all(v['files'] == 32 and v['sections'] == 512 and v['chunks'] == 128 for v in results.values())
    assert len({v['digest'] for v in results.values()}) == 1
    return dict(bytes=size, results=results,
                method='32 nested UTF-8 CRLF Markdown documents; eight warm runs after one warm-up per engine. '
                       'Shipped _iter_files/_hash_file/read_text vs collect_files/snapshot/decode, then '
                       'split_markdown and LLMExtractor._chunk. No DB, model or startup. Compare file hashes, '
                       'section metadata, bodies, token offsets and chunk text.')


EXPECTED = {
    'initial': dict(total=8, new_files=8, changed=0, unchanged=0, skipped=0, entities=28, relations=20),
    'unchanged': dict(total=8, new_files=0, changed=0, unchanged=8, skipped=0, entities=0, relations=0),
    'changed': dict(total=8, new_files=0, changed=1, unchanged=7, skipped=0, entities=4, relations=3),
}


def corpus(path):
    nested = path / 'notes'
    nested.mkdir(parents=True)
    for i in range(6):
        folder = path if i < 3 else nested
        file = folder / f'guide-{i}.md'
        file.write_text(f'# Guide {i}\nOverview {i}.\n\n## 계획\n작업 순서 {i}.\n\n## Results\n'
                        f'Sample {i} {"orbitalpha" if i == 5 else "complete"}.\n', encoding='utf-8')
    for i in range(2):
        (nested / f'log-{i}.txt').write_text(f'기록 {i}: plain text observation.\n', encoding='utf-8')
    return nested / 'guide-5.md'


def verify(db, changed):
    with closing(sqlite3.connect(db)) as conn:
        assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        assert not conn.execute('PRAGMA foreign_key_check').fetchall()
        assert conn.execute('SELECT writing FROM lifecycle_state').fetchone() == (0,)
        assert conn.execute("SELECT count(*) FROM lifecycle_sources WHERE state='applied' "
                            'AND revision=applied_revision').fetchone() == (8,)
        assert conn.execute('SELECT count(*),sum(revision=2) FROM lifecycle_versions').fetchone() == (8 + changed, changed)
        assert conn.execute('SELECT sum(active),sum(1-active) FROM lifecycle_evidence').fetchone() == (48, 7 * changed)
        assert dict(conn.execute('SELECT type,count(*) FROM entities GROUP BY type')) == {'document': 8, 'section': 20}
        assert conn.execute('''SELECT count(*),count(DISTINCT r.source_id),count(DISTINCT r.target_id),
            sum(d.type='document' AND s.type='section' AND r.relation_type='contains') FROM relations r
            JOIN entities d ON d.id=r.source_id JOIN entities s ON s.id=r.target_id''').fetchone() == (20, 8, 20, 20)
        for token, present in [('orbitalpha', not changed), ('orbitomega', changed)]:
            # Query the index itself: external-content reads without MATCH can hide stale postings.
            hits = conn.execute('SELECT rowid FROM entity_fts WHERE entity_fts MATCH ? ORDER BY rowid', (token,)).fetchall()
            rows = conn.execute('SELECT rowid,type FROM entities WHERE instr(properties,?) ORDER BY rowid', (token,)).fetchall()
            assert hits == [(id_,) for id_, _ in rows] and bool(hits) == present, (token, hits, rows)
            assert sum(kind == 'section' for _, kind in rows) == present

        # Omit clocks, not identities, revisions, inactive evidence or projected properties.
        state = [conn.execute(sql).fetchall() for sql in (
            'SELECT generation,wiki_dirty FROM lifecycle_state',
            'SELECT job_id,request_digest FROM lifecycle_jobs ORDER BY job_id',
            'SELECT source_id,location,kind,scope_id,source_channel,revision,applied_revision,applied_digest,'
            'content_hash,state,checkpoint FROM lifecycle_sources ORDER BY source_id',
            'SELECT source_id,revision,token,state FROM lifecycle_versions ORDER BY source_id,revision',
            'SELECT * FROM lifecycle_evidence ORDER BY source_id,revision,kind,target_id',
            'SELECT id,type,name,properties,version,scope_id,source_channel FROM entities ORDER BY id',
            'SELECT id,source_id,target_id,relation_type,properties,version,scope_id,source_channel FROM relations ORDER BY id',
        )]
        return hashlib.sha256(json.dumps(state).encode()).hexdigest()


def benchmark(packaged, native, root):
    from mnemosyne.graph import KnowledgeGraph, lifecycle
    from mnemosyne.ingest import documents

    core = lifecycle._native
    if getattr(core, 'GRAPH_DOCUMENT_FORMAT', None) != 1:
        raise SystemExit('Install the document indexing wheel before comparing engines')
    source = inspect.getsource(documents).encode('utf-8')
    folder = root / 'corpus'
    edited = corpus(folder)
    original = edited.read_bytes()
    mtime = edited.stat().st_mtime_ns
    replacement = original.replace(b'orbitalpha', b'orbitomega')
    seed = root / 'seed.db'
    with closing(KnowledgeGraph(str(seed))) as kg:
        assert kg.conn.execute('PRAGMA journal_mode').fetchone()[0] == 'wal'

    env = dict(os.environ, PYTHONPATH=str(ROOT), PYTHONUTF8='1', PYTHONIOENCODING='utf-8',
               HOME=str(root), USERPROFILE=str(root))
    commands = {'packaged': [packaged], 'module': [sys.executable, '-m', 'mnemosyne'], 'native': [native]}
    versions = {name: subprocess.check_output([*cmd, '--version'], cwd=root, env=env, timeout=30).decode().strip()
                for name, cmd in commands.items()}
    results = {}

    def sequence(mode, i):
        db = root / f'{mode}-{i}.db'
        shutil.copyfile(seed, db)
        edited.write_bytes(original)
        os.utime(edited, ns=(mtime, mtime))
        process = mode in commands
        if process:
            args = ([packaged, '-c', PACKAGED, db, folder] if mode == 'packaged' else
                    [*commands[mode], 'ingest', 'index', folder, '--db-path', db])
        with nullcontext() if process else closing(KnowledgeGraph(str(db))) as graph:
            for case, expected in EXPECTED.items():
                if case == 'changed':
                    edited.write_bytes(replacement)
                    os.utime(edited, ns=(mtime, mtime + 1_000_000_000))
                if process:
                    data = source if mode == 'packaged' else None
                    start = perf_counter_ns()
                    output = subprocess.check_output(args, cwd=root, env=env, input=data, timeout=30)
                    elapsed = perf_counter_ns() - start
                    stats = json.loads(output)
                else:
                    start = perf_counter_ns()
                    stats = documents.index_documents(graph, folder)
                    elapsed = perf_counter_ns() - start
                assert stats == expected, (mode, case, stats)
                digest = verify(db, case == 'changed')
                row = results.setdefault(case, dict(stats=stats, digest=digest, samples_ms={}))
                assert row['digest'] == digest, (mode, case, digest, row['digest'])
                if case == 'unchanged':
                    assert digest == results['initial']['digest']
                if process or i:
                    row['samples_ms'].setdefault(mode, []).append(elapsed / 1e6)

    order = list(commands)
    for i in range(3):
        for mode in order[i:] + order[:i]:
            sequence(mode, i)
    try:
        engines = [('python', None), ('rust_wheel', core)]
        for i in range(7):
            for mode, engine in (reversed(engines) if i % 2 else engines):
                lifecycle._native = engine
                sequence(mode, i)
    finally:
        lifecycle._native = core

    for row in results.values():
        row['median_ms'] = {k: median(v) for k, v in row['samples_ms'].items()}
    return dict(platform=platform.platform(), python=platform.python_version(), sqlite=sqlite3.sqlite_version,
                versions=versions, executable_bytes={'packaged': packaged.stat().st_size, 'native': native.stat().st_size},
                method='Each empty WAL copy indexes the same nested Korean/English corpus (6 Markdown files with '
                       '3 sections each, 2 TXT), repeats unchanged, then reindexes one same-length Markdown edit. '
                       'Three rotated fresh-process trials after --version include startup, DB open/close, JSON output '
                       'and exit. Packaged 0.15 lacks ingest index: -c executes the current documents module source '
                       'from stdin against its Python graph API with lifecycle._native=None. Module with wheel and '
                       'native use ingest index. Six alternating in-process Python/wheel pairs after one discarded '
                       'pair time index_documents only. Fixture edits, copies and DB/FTS verification excluded.',
                preprocessing=preprocessing(packaged, root, env), results=results)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(benchmark(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(temp).resolve()), indent=2))
