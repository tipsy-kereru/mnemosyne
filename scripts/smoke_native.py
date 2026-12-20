"""Check a relocated, Python-free CLI against the application's graph contract."""

import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from pathlib import Path
from queue import Queue
from threading import Thread
from time import perf_counter_ns

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))


def smoke_mcp(run, exe, root, env):
    db = root / 'mcp 테스트.db'
    command = [exe, 'mcp', 'serve', '--db-path', db]
    missing = subprocess.run(command, cwd=root, env=env, input=b'', capture_output=True, timeout=10)
    assert missing.returncode and not db.exists()
    run('graph', 'init', '--db-path', db)
    scope = run('scope', 'create', 'project', 'orchard', '--db-path', db)['id']
    frames = [b'{', b' ' * (8 * 1024 * 1024 + 1)]
    ids = []

    def rpc(method, params=None, notify=False):
        msg = dict(jsonrpc='2.0', method=method, params=params or {})
        if not notify:
            msg['id'] = str(len(ids))
            ids.append(msg['id'])
        frames.append(json.dumps(msg).encode())
        return len(ids) - 1

    def call(tool, **args):
        return rpc('tools/call', dict(name='mnemosyne_' + tool, arguments=args))

    early = rpc('tools/list')
    init = rpc('initialize', dict(protocolVersion='2024-11-05', capabilities={},
                                  clientInfo=dict(name='smoke', version='1')))
    rpc('notifications/initialized', notify=True)
    catalog = rpc('tools/list')
    rpc('tools/call', dict(name='mnemosyne_create_entity', arguments=dict(id='ghost', type='task', name='Ghost')), True)
    unknown = call('delete_entity', entity_id='ghost')
    invalid = call('create_entity', id='bad', type='risk', name='Bad', auto_write='true')
    pending = call('create_entity', id='b', type='risk', name='Apple', project='orchard')
    before = call('stats')
    first = call('create_entity', id='a', type='task', name='Apple', scope_id=scope, properties={'key': '기록'})
    duplicate = call('create_entity', id='a', type='task', name='Other')
    approved = call('create_entity', id='b', type='risk', name='Apple', project='orchard', auto_write=True)
    blocked = call('update_entity', entity_id='b', type='task')
    isolated = call('create_entity', id='secret', type='task', name='Apple', source_channel='work-slack')
    moved = call('update_entity', entity_id='a', scope_id='other')
    updated = call('update_entity', entity_id='a', name='Apple 작업')
    fetched = call('get_entity', entity_id='a')
    linked = call('create_relation', id='edge', source_id='a', target_id='b', relation_type='calls', scope_id=scope)
    query = call('query', query='relation:calls', project='orchard')
    hidden = call('query', query='entity:task@project:orchard', scope_id='other')
    ranked = call('search', term='Apple', source_channel='mcp', limit=1)
    listed = call('list_entities', type='task', scope_id=scope)
    after = call('stats')
    note = root / 'mcp-note.md'
    note.write_text('# 과수원\n- [ ] 물주기\n', encoding='utf-8')
    wiki = dict(wiki_root=str(root / 'mcp-wiki'))
    preview = call('add', text='Preview', dry_run=True)
    forbidden = call('add', text='unsafe', model_command='not-authorized')
    added = call('add', target=str(note), project='orchard')
    scan = call('update', path=str(note), project='orchard')
    extracted = call('extract', source=str(note), domain='coding')
    published = call('wiki_rebuild', **wiki)
    status = call('wiki_status', **wiki)
    lint = call('wiki_lint', **wiki)
    plan = call('wiki_prune', **wiki)
    asked = call('ask', question='Apple', project='orchard')
    chatted = call('chat', message='Apple', project='orchard', source_channel='mcp')
    bad_model = call('ask', question='Apple', model_command='not-authorized')
    missing_session = call('chat', message='Apple', session_id='ghost')
    ping = rpc('ping')
    proc = subprocess.run(command, cwd=root, env=env, input=b'\n'.join(frames) + b'\n',
                          capture_output=True, timeout=20)
    assert proc.returncode == 0, proc.stderr
    parse, oversized, *replies = map(json.loads, proc.stdout.splitlines())
    assert parse['error']['code'] == -32700 and oversized['error']['code'] == -32600
    assert [r['id'] for r in replies] == ids
    assert replies[early]['error']['code'] == -32002
    assert replies[init]['result']['protocolVersion'] == '2024-11-05'
    assert replies[ping]['result'] == {}
    assert {t['name'] for t in replies[catalog]['result']['tools']} == {
        'mnemosyne_' + name for name in ('search', 'query', 'list_entities', 'get_entity', 'stats',
                                         'create_entity', 'update_entity', 'create_relation',
                                         'add', 'update', 'extract', 'wiki_rebuild', 'wiki_status',
                                         'wiki_lint', 'wiki_prune', 'ask', 'chat')}
    for index in (unknown, invalid, forbidden, bad_model):
        assert replies[index]['error']['code'] == -32602
    for index in (duplicate, isolated, moved, missing_session):
        assert replies[index]['result']['isError']

    def body(index):
        result = replies[index]['result']
        assert not result['isError'], result
        return json.loads(result['content'][0]['text'])

    assert body(before)['entities'] == 0
    assert body(pending)['status'] == body(blocked)['status'] == 'review_pending'
    assert body(first)['source_channel'] == 'mcp' and body(approved)['scope_id'] == scope
    assert body(updated)['history_count'] == 2 and body(updated)['properties'] == {'key': '기록'}
    assert [v['name'] for v in body(fetched)['history']] == ['Apple 작업', 'Apple']
    assert body(linked)['relation_type'] == 'calls' and body(query)['results'][0]['id'] == 'edge'
    assert body(hidden)['results'] == []
    assert body(ranked)['truncated'] and body(ranked)['count'] == 1
    assert [e['id'] for e in body(listed)['entities']] == ['a']
    assert body(after)['entities'] == 2 and body(after)['relations'] == 1
    assert body(preview)['dry_run'] and body(added)['relations_added'] == 1
    assert body(scan)['unchanged'] == 1 and body(extracted)['entities_stored'] == 2
    assert body(published)['rebuilt'] and body(status)['entity_pages'] >= 4
    assert not body(lint)['errors'] and not body(plan)['tombstone_paths']
    assert body(asked)['degraded'] and {c['id'] for c in body(asked)['citations']} & {'a', 'b'}
    first = body(chatted)
    assert first['turn_id'] and first['citations']
    resume = ('chat', 'Apple', '--session-id', first['session_id'], '--db-path', db)
    run(*resume, '--project', 'other', code=1)
    run(*resume, '--source-channel', 'cli', code=1)
    second = run(*resume)
    assert second['session_id'] == first['session_id'] and second['turn_id'] != first['turn_id']
    from mnemosyne.query.chat_store import ChatStore
    with closing(sqlite3.connect(db)) as conn:
        store = ChatStore(conn)
        turns = store.list_turns(first['session_id'])
        assert [t['role'] for t in turns] == ['user', 'assistant'] * 2
        assert turns[-1]['citations'] == second['citations']
        assert store.archive_session(first['session_id'])
    run(*resume, code=1)
    assert run('graph', 'stats', '--db-path', db)['relations'] == 3
    print('Native MCP passed: graph, ingestion, Wiki, ask/chat, approval, isolation and history')


def smoke_conversation(run, root):
    from mnemosyne.query.chat_store import ChatStore

    db = root / '대화.db'
    opts = ('--db-path', db)
    run('graph', 'init', *opts)
    run('ingest', 'add', '--text', '# Orchard\nTODO: waterplants', *opts)
    answer = run('ask', 'waterplants', *opts)
    assert answer['degraded'] and 'waterplants' in answer['answer'] and answer['citations']
    assert set(answer) == {'plan', 'citations', 'answer', 'degraded'}
    assert run('ask', 'waterplants', *opts, '--source-channel', 'mcp')['citations'] == []
    related = run('ask', 'What contains waterplants?', *opts)
    assert related['plan']['intent'] == 'relation_query' and 'Orchard' in related['answer']
    assert any(c['type'] == 'relation' for c in related['citations'])
    run('ask', 'waterplants', *opts, '--source-channel', 'work-slack', code=1)
    with closing(sqlite3.connect(db)) as conn:
        assert not conn.execute("SELECT 1 FROM sqlite_master WHERE name='chat_turns'").fetchone()
        store = ChatStore(conn)
        sid = store.create_session()
        store.append_turn(sid, 'user', 'waterplants')
        store.append_turn(sid, 'assistant', answer['answer'], answer['citations'])
        result = run('chat', 'waterplants', *opts, '--session-id', sid,
                     '--model-command', root / 'missing-model')
        assert result['degraded'] and result['session_id'] == sid
        assert store.list_turns(sid)[-1]['turn_id'] == result['turn_id']
        secret = 'ghp_' + 'A' * 36
        run('chat', secret, *opts, '--session-id', sid)
        turns = store.list_turns(sid)
        assert len(turns) == 6 and secret not in str(turns) and '[REDACTED:github-token]' in turns[-2]['content']
        assert conn.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
    print('Native conversation passed: read-only ask, channel filtering, Python resume, fallback, redaction')


def smoke_ingest(run, root):
    db = root / 'ingest.db'
    raw, wiki = root / 'raw', root / 'pages'
    run('graph', 'init', '--db-path', db)
    opts = ('--db-path', db)
    add = ('ingest', 'add', *opts, '--text', '# 과수원\n- [ ] 물주기', '--raw-root', raw, '--wiki-root', wiki)
    assert run(*add, '--dry-run')['relations_added'] == 1
    assert not raw.exists() and not wiki.exists() and not run('graph', 'stats', *opts)['entities']
    run('ingest', 'add', *opts, '--text', '---\nsource_channel: work-slack\n---\nsecret', code=1)
    run('ingest', 'add', *opts, 'http://127.0.0.1/', code=1)
    saved = run(*add)
    note = Path(saved['raw_path'])
    assert note.is_file() and saved['wiki']['rebuilt']
    assert run('wiki', 'doctor', *opts, '--wiki-root', wiki)['ok']
    update = ('ingest', 'update', raw, *opts)
    assert run(*update)['unchanged'] == 1
    note.write_text('# 변경\n- [ ] 기록하기', encoding='utf-8')
    assert run(*update, '--stats')['changed'] == run(*update)['changed'] == 1
    assert run(*update)['unchanged'] == 1
    note.unlink()
    assert run(*update, '--prune')['pruned'] == 1
    code = root / 'orchard.rs'
    code.write_text('fn water() {}\nfn tend() { water(); }', encoding='utf-8')
    extract = ('ingest', 'extract', code, *opts, '--incremental', '--domain', 'coding')
    assert run(*extract)['relations_stored'] >= 3
    assert run(*extract)['files_skipped'] == 1
    book = root / 'book.md'
    book.write_text('# Orchard\n' + 'apple ' * 7802 + 'lastword', encoding='utf-8')
    assert run('ingest', 'add', book, *opts)['long_document']
    with closing(sqlite3.connect(db)) as conn:
        assert conn.execute("SELECT count(*) FROM tree_node_fts WHERE tree_node_fts MATCH 'lastword'").fetchone()[0]
        assert conn.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
    print('Native ingestion passed: dry run, isolation, update, prune, code, long documents and Wiki')


def smoke(binary, root):
    from mnemosyne.graph import Entity, KnowledgeGraph, Relation
    from mnemosyne.graph.project import detect_project

    exe = Path(shutil.copy2(binary, root / ('native cli' + binary.suffix)))
    db = root / '테스트 graph.db'
    env = {k: os.environ[k] for k in ('SYSTEMROOT', 'WINDIR', 'TEMP', 'TMP') if k in os.environ}
    env.update(PATH='', HOME=str(root), USERPROFILE=str(root), PYTHONHOME=str(root / 'no-python'))

    def run(*args, code=0, request=None):
        data = request if request is None or isinstance(request, bytes) else json.dumps(request).encode()
        proc = subprocess.run([exe, *args], cwd=root, env=env, input=data, capture_output=True, timeout=10)
        assert proc.returncode in ((code,) if isinstance(code, int) else code), (args, proc.returncode, proc.stderr)
        if proc.returncode == 1:
            if proc.stdout and '--wiki-root' in args and 'apply' in args:
                failure = json.loads(proc.stdout)
                assert failure['graph_committed'] and failure['wiki_dirty'] and failure['wiki_error']
                return failure
            assert not proc.stdout and proc.stderr, args
            return None
        return json.loads(proc.stdout)

    def graph(*args, code=0):
        return run('graph', *args, '--db-path', db, code=code)

    graph('stats', code=1)
    assert not db.exists()
    smoke_mcp(run, exe, root, env)
    smoke_ingest(run, root)
    smoke_conversation(run, root)
    smoke_migration(run, root)
    smoke_documents(run, root)
    smoke_code(run, root)
    smoke_watch(run, exe, root, env)
    (root / '.mnemosyne').mkdir()
    smoke_registry(run, root)
    project, identity = detect_project(root)
    with closing(KnowledgeGraph(str(db))) as kg:
        assert graph('stats') == kg.get_stats()
        smoke_writes(run, root / '새 graph.db', schema(kg.conn))
        scope = kg.register_project(identity, 'alpha', str(project))
        topic = kg.create_scope('topic', 'notes', scope).id
        session = kg.create_scope('session', 'today', topic).id
        other = kg.create_scope('project', 'beta').id
        kg.create_scope('project', 'private', source_channel='work-slack')
        for key, name, sid, channel in (
            ('hidden', 'start', scope, 'work-slack'), ('a', 'start', scope, 'code'),
            ('b', '내부 처리', topic, 'code'), ('c', 'end', session, 'code'),
            ('d', 'outside', other, 'code'), ('g', 'global', None, 'notes'),
        ):
            kg.add_entity(Entity(key, 'task', name, {'number': 2**70, 'key': 'alpha'}, '', ''), sid, channel)
        for key, a, b, sid, channel, kind in (
            ('1', 'a', 'b', topic, 'code', 'calls'), ('2', 'b', 'c', session, 'code', 'calls'),
            ('3', 'a', 'b', topic, 'code', 'last'), ('4', 'a', 'c', scope, 'work-slack', 'secret'),
            ('5', 'a', 'hidden', scope, 'code', 'calls'), ('6', 'a', 'd', scope, 'code', 'calls'),
        ):
            kg.add_relation(Relation(key, a, b, kind, {}, ''), sid, channel)

        def snapshot():
            # Never open a database file that kg holds: closing any descriptor on POSIX drops
            # SQLite's locks, so the CLI would see no other connection and delete the WAL.
            return {p.name: (p.stat().st_size, p.stat().st_mtime_ns)
                    for p in (db, Path(str(db) + '-wal')) if p.exists()}

        before = snapshot()
        for expression in (
            'entity:task', 'entity:task[st*]@channel:code', 'entity:task@project:missing',
            'entity:task@session:today', 'entity:task@project:alpha@siblings',
            'entity:task@after:1900@before:2100', 'relation:calls@topic:notes',
            'relation:calls(a,b)', 'scope:alpha', 'scope:private', 'path:start,end',
            'path:start,start', 'path:end,start', 'path:start,outside@project:alpha',
            'path:(a,c)', 'path:start,end@session:today@project:beta',
            'entity:task@topic:notes@project:beta', 'entity:task@topic:notes@project:beta@siblings',
            'search:내부-처리', 'search:ＡＬＰＨＡ@project:alpha', 'search:"unterminated',
            'search:alpha@channel:work-slack', 'unknown:query',
        ):
            expected = kg.query(expression)
            code = 2 if expected.get('error') == 'slack_isolated' else 0
            assert graph('query', expression, '--global', code=code) == expected, expression
        assert graph('query', '--query', 'entity:task') == kg.query('entity:task@project:alpha')
        assert graph('query', 'entity:task', '--project', 'beta') == kg.query('entity:task@project:beta')
        assert graph('stats') == graph('query', '--stats', 'entity:task') == kg.get_stats()
        assert graph('search', '내부처리') == kg.query('search:내부처리')
        assert graph('path', 'start', 'end') == kg.query('path:start,end')
        graph('query', 'path:missing-comma', code=1)
        graph('query', 'entity:task@projet:typo', code=1)
        graph('query', 'entity:task@scope_id:alpha', code=1)
        assert snapshot() == before
        smoke_wiki(run, root, kg)
        kg.conn.execute("UPDATE entities SET name='pending' WHERE id='a'")
        assert graph('path', 'start', 'end')['path'] == ['a', 'b', 'c']
        kg.conn.rollback()
        kg.conn.execute('DROP TABLE IF EXISTS entity_fts')
        kg.conn.commit()
        assert graph('search', '내부-처리@channel:code') == kg.query('search:내부-처리@channel:code')
        assert not kg.conn.execute("SELECT 1 FROM sqlite_master WHERE name='entity_fts'").fetchone()
    db.write_bytes(b'not a database')
    graph('stats', code=1)
    assert db.read_bytes() == b'not a database'
    print('Native CLI passed: visibility, DSL, search, WAL snapshot, read-only and error paths')


def smoke_code(run, root):
    db = root / 'code.db'
    folder = root / '소스'
    folder.mkdir()
    file = folder / 'entry.py'
    file.write_bytes(b'import math\ndef helper(x): return math.sqrt(x)\ndef start(): return helper(4)\n')
    for name in ('.hidden', 'target', 'node_modules', 'venv', '__pycache__', 'excluded'):
        (folder / name).mkdir()
        (folder / name / 'skip.py').write_bytes(b'def ignored(): pass\n')
    (folder / 'readme.md').write_bytes(b'not code')
    paths = [folder, '--exclude', folder / 'excluded']
    rows = run('ingest', 'extract', *paths, '--scope-id', 'demo', '--source-channel', 'editor')
    assert [(r['name'], r['line_start']) for r in rows] == [('helper', 2), ('start', 3)]
    assert all(r['scope_id'] == 'demo' and r['source_channel'] == 'editor' for r in rows)
    run('graph', 'init', '--db-path', db)

    def index(*args, code=0):
        return run('ingest', 'index', *paths, '--code', '--db-path', db, *args, code=code)

    expected = dict(
        total=1, new_files=1, changed=0, unchanged=0, skipped=0, entities=5, relations=5, skipped_files=[]
    )
    assert index('--dry-run') == expected
    index('--source-channel', 'work-slack', code=1)
    index('--scope-id', 'missing', code=1)
    assert index() == expected
    assert index()['unchanged'] == 1
    assert run('graph', 'query', 'relation:calls', '--db-path', db)['count'] == 2
    file.write_bytes(b'def broken(:\n')
    assert 'syntax error' in index()['skipped_files'][0]['error']
    assert run('graph', 'search', 'helper', '--db-path', db)['count']
    file.write_bytes(b'def renamed(): pass\n')
    assert index()['changed'] == 1
    assert not run('graph', 'search', 'helper', '--db-path', db)['count']
    assert run('graph', 'search', 'renamed', '--db-path', db)['count']
    print('Native code passed: extraction, exclusions, structure, isolation, failed parse and retry')

    project_db = root / 'project.db'
    run('graph', 'init', '--db-path', project_db)
    project = ('ingest', 'index', *paths, '--code', '--project-graph', '--db-path', project_db)
    run(*project, code=1)
    run('project', 'register', folder, '--name', 'demo', '--db-path', project_db)
    (folder / 'caller.py').write_bytes(b'from entry import renamed as action\ndef main(): action()\n')
    preview = run(*project, '--dry-run')
    assert preview['cross_file_calls'] == 1 and preview['new_files'] == 2
    assert run(*project) == preview
    assert run(*project)['hashed_files'] == 0
    assert run(*project, '--full-scan')['hashed_files'] == 2
    assert run(*project, '--changed', 'entry.py', '--changed', './entry.py')['hashed_files'] == 1
    run(*project, '--changed', '../outside.py', code=1)
    run(*project, '--git-changes', code=1)
    file.write_bytes(b'def renamed(): return 2\n')
    body = run(*project)
    assert body['parsed_files'] == 1 and body['relinked_files'] == body['fact_writes'] == 0
    assert body['hashed_files'] == body['cache_writes'] == 1
    assert body['entities'] == body['relations'] == body['retired'] == 0
    query = ('--project', 'demo', '--db-path', project_db)
    for kind in ('depends_on', 'calls', 'imports_symbol'):
        assert run('graph', 'query', 'relation:' + kind, *query)['count'] == 1
    file.write_bytes(b'def broken(:\n')
    assert [f['path'] for f in run(*project)['skipped_files']] == ['entry.py']
    assert run('graph', 'query', 'relation:imports_symbol', *query)['count'] == 1
    file.unlink()
    diff = run(*project)
    assert diff['affected'] == ['caller.py', 'entry.py'] and diff['parsed_files'] == 0
    assert diff['relinked_files'] == 1 and diff['retired'] > 0
    assert not run('graph', 'query', 'relation:depends_on', *query)['count']
    assert run(*project)['unchanged'] == 1
    print('Native project graph passed: registered root, dry-run, scoped queries, failure and deletion')


@contextmanager
def watch(command, root, env, *, include_process=False):
    # Blocking pipe reads also work on Windows. Timestamp before JSON decoding or SQL checks.
    messages = Queue()

    def read_lines():
        for line in proc.stdout:
            messages.put((perf_counter_ns(), line))
        messages.put((perf_counter_ns(), b""))

    reader = Thread(target=read_lines, daemon=True)
    start = perf_counter_ns()
    with subprocess.Popen(command, cwd=root, env=env, stdout=subprocess.PIPE) as proc:
        try:
            reader.start()
            yield (messages, start, proc) if include_process else (messages, start)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
            reader.join(timeout=5)
            assert not reader.is_alive(), "watch stdout did not close"


def smoke_watch(run, exe, root, env):
    folder = root / '감시'
    excluded = folder / 'excluded'
    excluded.mkdir(parents=True)
    (excluded / 'skip.py').write_bytes(b'def broken(:')
    db = folder / 'graph.db'
    provider = folder / 'entry.py'
    consumer = folder / 'client.py'
    original = b'def work(): return 1\n'
    provider.write_bytes(original)
    consumer.write_bytes(b'from entry import work\ndef use(): work()\n')
    args = (folder, '--db-path', db, '--exclude', excluded)
    command = [exe, 'ingest', 'watch', *args]
    run(*command[1:], code=1)
    assert not db.exists()
    run('graph', 'init', '--db-path', db)
    run(*command[1:], code=1)
    run('project', 'register', folder, '--name', 'watched', '--db-path', db)
    run(*command[1:], '--debounce-ms', '0', code=1)
    run(*command[1:], '--reconcile-secs', '0', code=1)
    run(*command[1:], '--source-channel', 'work-slack', code=1)

    def receive(event='indexed'):
        _, line = messages.get(timeout=10)
        assert line, 'watch exited before reporting a batch'
        reply = json.loads(line)
        assert reply['event'] == event, reply
        return reply

    def verify(total, cross):
        stats = run('ingest', 'index', *args, '--code', '--project-graph', '--dry-run', '--full-scan')
        assert stats['total'] == stats['unchanged'] == stats['hashed_files'] == total, stats
        assert not stats['removed'] and stats['cross_file_calls'] == cross, stats
        assert run('graph', 'query', 'relation:imports_symbol', '--db-path', db)['count'] == cross

    with watch(command, root, env) as (messages, _):
        ready = receive('ready')
        assert ready['reason'] == 'startup' and ready['stats']['hashed_files'] == 2
        provider.write_bytes(b'def edit(): return 2\n')
        edited = receive()
        assert edited['mode'] == 'paths' and edited['stats']['hashed_files'] == 1, edited
        assert edited['stats']['affected'] == ['client.py', 'entry.py']
        verify(2, 0)
        provider.write_bytes(b'def broken(:')
        skipped = receive()['stats']['skipped_files']
        assert [f['path'] for f in skipped] == ['entry.py'] and 'syntax' in skipped[0]['error']
        assert run('graph', 'search', 'edit', '--db-path', db)['count']
        provider.write_bytes(original)
        recovered = receive()
        assert recovered['mode'] == 'paths' and recovered['stats']['skipped'] == 0, recovered
        verify(2, 1)
        moved = folder / 'moved.py'
        provider.rename(moved)
        renamed = receive()['stats']
        assert renamed['new_files'] == renamed['removed'] == 1, renamed
        verify(2, 0)
        moved.unlink()
        assert receive()['stats']['removed'] == 1
        verify(1, 0)
        temp = folder / '.saving'
        temp.write_bytes(original)
        temp.replace(provider)
        assert receive()['stats']['new_files'] == 1
        verify(2, 1)
        package = root / 'package'
        package.mkdir()
        (package / 'feature.py').write_bytes(b'def feature(): pass\n')
        package.rename(folder / 'package')
        assert receive()['mode'] == 'full'
        verify(3, 1)
        with closing(sqlite3.connect(db)) as conn:
            conn.executescript("CREATE TRIGGER deny BEFORE INSERT ON lifecycle_jobs "
                               "BEGIN SELECT RAISE(ABORT,'denied'); END;")
            provider.write_bytes(b'def pending(): pass\n')
            assert 'denied' in receive('error')['message']
            assert not run('graph', 'search', 'pending', '--db-path', db)['count']
            conn.execute('DROP TRIGGER deny')
        # The failed provider write must recover even though only the consumer notifies.
        consumer.write_bytes(b'from entry import pending\ndef use(): pending()\n')
        recovered = receive()
        assert recovered['reason'] == 'recovery' and recovered['stats']['changed'] == 2
        verify(3, 1)
    provider.unlink()
    with watch(command, root, env) as (messages, _):
        restarted = receive('ready')
        assert restarted['stats']['removed'] == 1 and restarted['stats']['hashed_files'] == 2
        verify(2, 0)
    print('Native watch passed: live files, moves, atomic saves, rollback, restart and full-scan parity')


def smoke_documents(run, root):
    from mnemosyne.graph import KnowledgeGraph

    db = root / 'documents.db'
    folder = root / '로컬 문서'
    folder.mkdir()
    note = folder / '안내.md'
    note.write_text('# 안내\namberquill\n', encoding='utf-8')
    (folder / '기록.txt').write_text('고요 ' * 410 + '꼬리표식', encoding='utf-8')
    (folder / 'index.markdown').write_text('# Index\nsilverleaf\n', encoding='utf-8')
    (folder / 'wiki.md').write_text('<!-- MNEMOSYNE:GENERATED:START -->\nignored\n'
                                    '<!-- MNEMOSYNE:GENERATED:END -->', encoding='utf-8')
    excluded = folder / 'excluded'
    excluded.mkdir()
    for path in (folder / '.hidden.md', excluded / 'skip.txt', folder / 'other.csv'):
        path.write_bytes(b'ignored')

    def index(path, *args, code=0):
        return run('ingest', 'index', path, '--db-path', db, *args, code=code)

    scan = (folder, '--exclude', excluded)
    initial = dict(total=4, new_files=3, changed=0, unchanged=0, skipped=1, entities=7, relations=4)
    index(note, code=1)
    index(note, '--dry-run', code=1)
    assert not db.exists()
    with closing(KnowledgeGraph(str(db))) as kg:
        def state():
            return kg.conn.execute("""SELECT generation, (SELECT count(*) FROM entity_history),
                                      (SELECT count(*) FROM lifecycle_sources) FROM lifecycle_state""").fetchone()

        def search(term):
            result = run('graph', 'search', term, '--db-path', db)
            assert result == kg.query('search:' + term)
            return result['results']

        isolated = kg.create_scope('project', 'private', source_channel='work-slack')
        invalid = root / 'invalid.txt'
        invalid.write_bytes(b'\xff')
        before = state()
        index(note, '--source-channel', 'work-slack', code=1)
        index(note, '--scope-id', isolated.id, code=1)
        index(note, '--scope-id', 'missing', code=1)
        index(invalid, code=1)
        assert index(*scan, '--dry-run') == initial
        assert state() == before and not kg.query('entity:document')['count']

        assert index(*scan) == initial
        run('ingest', 'add', note, '--db-path', db, code=1)
        run('ingest', 'extract', note, '--db-path', db, code=1)
        assert run('graph', 'query', 'entity:document', '--global', '--db-path', db)['count'] == 3
        assert kg.query('relation:contains')['count'] == 4
        assert search('꼬리표식') and search('silverleaf') and not search('ignored')
        previous = search('amberquill')
        assert any(row['type'] == 'section' for row in previous)
        applied = state()
        assert index(*scan) == dict(initial, new_files=0, unchanged=3, entities=0, relations=0)
        assert state() == applied

        # Preserve size and mtime so only the content hash can distinguish the revision.
        stat = note.stat()
        note.write_text('# 안내\nazurequill\n', encoding='utf-8')
        os.utime(note, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        kg.conn.execute("""CREATE TRIGGER fail_document BEFORE INSERT ON lifecycle_jobs
                           BEGIN SELECT RAISE(ABORT,'failed replacement'); END""")
        kg.conn.commit()
        index(note, code=1)
        assert search('amberquill') == previous and not search('azurequill')
        kg.conn.execute('DROP TRIGGER fail_document')
        kg.conn.commit()
        assert index(note) == dict(total=1, new_files=0, changed=1, unchanged=0, skipped=0, entities=2, relations=1)
        assert search('azurequill') and not search('amberquill')
        assert kg.query('entity:document')['count'] == 3
    print('Native documents passed: filtering, dry-run, isolation, search, replay, rollback and retry')


def smoke_registry(run, root):
    from dataclasses import asdict
    from unittest.mock import patch

    from mnemosyne.graph import Entity, KnowledgeGraph, Relation, lifecycle
    from mnemosyne.graph.project import detect_project

    db = root / '등록 graph.db'
    path, identity = detect_project(root)
    metadata = {'labels': ['설계', None], 'flags': {'active': True}}
    register = ('project', 'register', '.', '--name', 'alpha', '--domain', 'docs',
                '--metadata', json.dumps(metadata))

    def cli(*args, code=0):
        return run(*args, '--db-path', db, code=code)

    for args in (register, ('project', 'migrate'), ('project', 'unregister', 'alpha'),
                 ('scope', 'create', 'project', 'legacy'), ('scope', 'delete', 'missing')):
        run(*args, code=1)
        cli(*args, code=1)
    cli('project', 'list', code=1)
    assert not db.exists()

    # Keep the Python reader and fixture writer independent of any installed wheel.
    with patch.object(lifecycle, '_native', None), closing(KnowledgeGraph(str(db))) as kg:
        kg.conn.executescript("""CREATE TRIGGER fail_register BEFORE INSERT ON projects
                                BEGIN SELECT RAISE(ABORT,'registration failed'); END;""")
        cli(*register, code=1)
        assert not kg.list_projects() and not kg.conn.execute('SELECT 1 FROM scopes').fetchone()
        kg.conn.execute('DROP TRIGGER fail_register')
        with ThreadPoolExecutor(2) as workers:
            first, second = workers.map(lambda _: cli(*register), range(2))
        project = kg.get_project_scope_id(str(path))
        assert project and first == second == {'scope_id': project}
        assert kg.conn.execute('SELECT COUNT(*) FROM scopes').fetchone()[0] == 1
        assert kg.get_project_by_hash(identity)['domain'] == 'docs'
        assert kg.get_scope(project).metadata == metadata
        kg.add_entity(Entity('a', 'task', 'start', {}, '', ''), project)
        entry, = kg.list_projects()
        entry['metadata'] = json.loads(entry['metadata'])
        assert entry['metadata'] == metadata and entry['entity_count'] == 1
        assert cli('project', 'list') == [entry]
        assert cli('project', 'show') == cli('project', 'show', identity) == cli('project', 'show', 'alpha') == entry

        outside = cli('scope', 'create', 'project', 'legacy')
        assert outside == asdict(kg.get_scope(outside['id']))
        hidden = kg.create_scope('project', 'private', source_channel='work-slack')
        for key, sid, channel in (('other', outside['id'], 'code'), ('secret', outside['id'], 'work-slack'),
                                  ('private', hidden.id, 'work-slack')):
            kg.add_entity(Entity(key, 'task', key, {}, '', ''), sid, channel)
        assert cli('scope', 'siblings', project) == [outside]
        assert cli('scope', 'get', hidden.id) is None and cli('scope', 'find', hidden.name) is None
        assert cli('scope', 'visible', hidden.id) == []
        cli('scope', 'create', 'project', 'blocked', '--source-channel', 'work-slack', code=1)
        cli('scope', 'create', 'topic', 'blocked', '--parent-id', hidden.id, code=1)
        cli('scope', 'delete', hidden.id, '--cascade', code=1)
        assert cli('project', 'migrate') == {'migrated': 1}
        assert cli('project', 'migrate') == {'migrated': 0}
        legacy = cli('project', 'show', 'legacy')
        assert legacy['scope_id'] == outside['id'] and legacy['entity_count'] == 1
        assert cli('project', 'show', 'private') is None
        assert cli('project', 'unregister', legacy['project_hash']) == {'unregistered': True}
        cli('scope', 'delete', outside['id'], code=1)
        assert kg.get_scope(hidden.id) == hidden and kg.get_entity('other').scope_id == outside['id']

        topic = kg.create_scope('topic', 'notes', project)
        session = cli('scope', 'create', 'session', 'today', '--parent-id', topic.id,
                      '--source-channel', 'code', '--metadata', json.dumps(metadata))
        sid = session['id']
        assert session == asdict(kg.get_scope(sid))
        assert session['metadata'] == metadata and session['source_channel'] == 'code'
        nested = cli('scope', 'create', 'session', 'later', '--parent-id', sid)
        leaf = nested['id']
        assert cli('scope', 'get', topic.id) == cli('scope', 'find', 'notes') == asdict(topic)
        assert cli('scope', 'find', 'today', '--scope-type', 'session') == session
        assert cli('scope', 'find', 'today', '--scope-type', 'topic') is None
        assert cli('scope', 'children', topic.id) == [session]
        assert cli('scope', 'descendants', topic.id) == [session, nested]
        assert cli('scope', 'ancestors', leaf) == [session, asdict(topic), asdict(kg.get_scope(project))]
        assert cli('scope', 'visible', sid) == [sid, leaf, topic.id, project, None]
        cli('scope', 'create', 'topic', 'bad', code=1)
        for kind, parent in (('project', project), ('topic', topic.id), ('session', project), ('topic', 'missing')):
            cli('scope', 'create', kind, 'bad', '--parent-id', parent, code=1)
        assert cli('scope', 'find', 'bad') is None

        kg.add_entity(Entity('b', 'task', 'end', {}, '', ''), leaf)
        kg.add_relation(Relation('edge', 'a', 'b', 'next', {}, ''), sid)
        assert cli('project', 'show')['entity_count'] == 1
        detected = cli('graph', 'query', 'entity:task')
        assert detected == kg.query('entity:task@project:alpha')
        assert {row['id'] for row in detected['results']} == {'a', 'b'}
        cli('scope', 'delete', project, '--cascade', code=1)
        assert cli('project', 'unregister', 'alpha') == {'unregistered': True}
        assert cli('project', 'unregister', identity) == {'unregistered': False}
        assert cli('project', 'show') is None and not kg.list_projects()

        def check_preserved():
            assert kg.get_scope(project) and asdict(kg.get_scope(leaf)) == nested
            assert kg.get_entity('a').scope_id == project and kg.get_entity('b').scope_id == leaf
            assert kg.get_relation('edge').scope_id == sid

        check_preserved()
        # Re-registering does not bind the new project to the old same-name scope.
        replacement = cli(*register)['scope_id']
        assert replacement != project and cli('graph', 'query', 'entity:task')['count'] == 0
        assert cli('graph', 'query', 'path:start,end@ToPiC:notes')['path'] == ['a', 'b']
        assert cli('graph', 'query', 'path:start,end@SESSION:today')['path'] == ['a', 'b']
        for missing in (None, ''):
            with kg.conn:
                kg.conn.execute('UPDATE projects SET scope_id=? WHERE project_hash=?', (missing, identity))
            cli('graph', 'query', 'entity:task', code=1)
            assert cli('graph', 'query', 'path:start,end', '--global')['path'] == ['a', 'b']
            assert cli('graph', 'query', 'entity:task', '--project', 'legacy')['count'] == 1
        with kg.conn:
            kg.conn.execute('UPDATE projects SET scope_id=? WHERE project_hash=?', (replacement, identity))
        assert cli('project', 'unregister', identity) == {'unregistered': True}
        cli('scope', 'delete', project, code=1)
        kg.conn.executescript("""CREATE TRIGGER fail_delete BEFORE DELETE ON scopes
                                BEGIN SELECT RAISE(ABORT,'scope deletion failed'); END;""")
        cli('scope', 'delete', project, '--cascade', code=1)
        check_preserved()
        kg.conn.execute('DROP TRIGGER fail_delete')
        assert cli('scope', 'delete', project, '--cascade') == {'deleted': True}
        assert cli('scope', 'delete', project) == {'deleted': False}
        assert all(kg.get_scope(key) is None for key in (project, topic.id, sid, leaf))
        assert kg.get_entity('a').scope_id is kg.get_entity('b').scope_id is kg.get_relation('edge').scope_id is None
        assert kg.get_entity('other').scope_id == outside['id']
        for key, name in (('literal', r'a\_%b'), ('decoy', r'a\Xb'), ('duplicate', 'end')):
            kg.add_entity(Entity(key, 'task', name, {}, '', ''))
        matches = cli('graph', 'query', r'entity:task[a\_%*]')['results']
        assert [row['id'] for row in matches] == ['literal']
        assert cli('graph', 'query', 'path:start,end')['path'] == ['a', 'b']
    print('Native registry passed: detection, concurrent registration, migration, hierarchy, isolation and rollback')


def smoke_wiki(run, root, kg):
    from mnemosyne.graph import lifecycle
    from mnemosyne.graph.lifecycle_wiki import read_current_wiki, rebuild_wiki

    wiki = root / '현재 위키'
    index = wiki / 'index.md'
    generated = wiki / 'sources' / 'nested' / 'old.md'
    manual = wiki / 'entities' / 'notes.md'
    generated.parent.mkdir(parents=True)
    manual.parent.mkdir()
    generated.write_text('<!-- MNEMOSYNE:GENERATED:START -->\nold notes', encoding='utf-8')
    manual.write_text('manual', encoding='utf-8')
    index.write_text('old index', encoding='utf-8')
    args = ('--db-path', kg.db_path, '--wiki-root', wiki)
    store = lifecycle.LifecycleStore(kg)
    assert store.status()['generation'] == 0
    result = run('lifecycle', 'rebuild', *args)
    assert result['generation'] == 1 and (result['entities'], result['relations']) == (5, 4), result
    assert result['paths'] == [str(index.resolve())]
    text = read_current_wiki(kg, wiki)
    assert '내부 처리' in text and 'work-slack' not in text and '"hidden"' not in text
    assert 'old notes' not in text and not generated.exists()
    assert manual.read_text() == 'manual'
    history = wiki / '.lifecycle-history'
    assert next(history.rglob('index.md')).read_text() == 'old index'
    assert 'old notes' in next(history.rglob('old.md')).read_text()
    original = index.read_bytes()
    assert run('lifecycle', 'rebuild', *args) == result and index.read_bytes() == original
    assert rebuild_wiki(kg, wiki) == result and index.read_bytes() == original

    token = dict(source_id='wiki', revision=1, source_version='one', content_hash='source',
                 ontology_version='1', extractor_version='1')
    run('lifecycle', 'apply', '-', '--db-path', kg.db_path, request=dict(
        token, action='observe', source_channel='test', location='app://wiki', kind='test'))
    record = dict(id='published', type='test', name='새로운 근거', properties={'value': 1e-7})
    replace = dict(token, action='replace', job_id='publish', complete=True, entities=[record],
                   relations=[], checkpoint={'cursor': 1})
    failure = run('lifecycle', 'apply', '-', '--db-path', kg.db_path, '--wiki-root', manual,
                  request=replace, code=1)
    assert failure['status'] == 'applied' and store.status()['wiki_dirty']
    assert kg.get_entity('published').name == '새로운 근거' and index.read_bytes() == original
    try:
        read_current_wiki(kg, wiki)
    except lifecycle.LifecycleError as exc:
        assert 'dirty' in str(exc)
    else:
        raise AssertionError('stale index accepted')
    recovered = run('lifecycle', 'rebuild', *args)
    assert recovered['generation'] == failure['generation'] and '새로운 근거' in read_current_wiki(kg, wiki)
    replay = run('lifecycle', 'apply', '-', *args, request=replace)
    assert replay['status'] == 'duplicate' and replay['wiki'] == recovered
    assert not list(wiki.glob('.lifecycle-build-*'))
    print('Native wiki passed: visible endpoints, archive, byte parity, post-commit failure and recovery')


def schema(conn):
    tables = {'entities', 'relations', 'entity_history', 'scopes', 'projects', 'entity_fts'}
    tables.update(row[0] for row in conn.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'lifecycle_%'"
    ))
    return {name: list(map(tuple, conn.execute(f'PRAGMA table_info({name})'))) for name in tables}


def seed_legacy(conn, count):
    conn.executescript("""
        PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE entities(id TEXT PRIMARY KEY,type TEXT NOT NULL,name TEXT NOT NULL,
            properties TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,version INTEGER DEFAULT 1);
        CREATE TABLE relations(id TEXT PRIMARY KEY,source_id TEXT NOT NULL,target_id TEXT NOT NULL,
            relation_type TEXT NOT NULL,properties TEXT,created_at TEXT NOT NULL,version INTEGER DEFAULT 1,
            source_channel TEXT NOT NULL DEFAULT 'legacy');
        CREATE TABLE notes(text TEXT);
        PRAGMA wal_checkpoint(TRUNCATE);
        INSERT INTO notes VALUES('개인 메모');
    """)
    conn.executemany("INSERT INTO entities VALUES(?,'task',?,?,'2020','2021',3)",
                     ((str(i), f'기록 {i}', '{"raw": 123456789012345678901}') for i in range(count)))
    conn.executemany("INSERT INTO relations VALUES(?,?,?,'next','{}','2021',2,'code')",
                     ((str(i), str(i), str(i + 1)) for i in range(count - 1)))
    conn.commit()


def smoke_migration(run, root):
    from mnemosyne.graph import KnowledgeGraph

    db = root / '구형 db.sqlite'
    args = ('--db-path', db)
    for command in ('migrate', 'backup'):
        run('graph', command, code=1)
        run('graph', command, *args, code=1)
        assert not db.exists()
    with closing(sqlite3.connect(db)) as conn:
        seed_legacy(conn, 2)
        original = conn.execute('SELECT * FROM entities ORDER BY id').fetchall()
        assert Path(str(db) + '-wal').stat().st_size > 32
        run('graph', 'write', '-', *args, request=dict(action='create', kind='entity', id='x',
                                                      type='task', name='test'), code=1)
        manual = run('graph', 'backup', *args)
        assert manual['status'] == 'backed_up'
        assert 'scope_id' not in {r[1] for r in conn.execute('PRAGMA table_info(entities)')}
        with ThreadPoolExecutor(2) as workers:
            attempts = list(workers.map(lambda _: run('graph', 'migrate', *args), range(2)))
        assert sorted(a['status'] for a in attempts) == ['current', 'migrated']
        auto, = root.glob(db.name + '.pre-lifecycle-*.bak')
        assert auto == Path(next(a['backup_path'] for a in attempts if a['backup_path']))
        assert conn.execute("SELECT count(*) FROM entity_fts WHERE entity_fts MATCH '기록'").fetchone() == (2,)
        assert conn.execute("SELECT version,source_channel,scope_id FROM relations").fetchone() == (2, 'code', None)
        assert conn.execute("SELECT version,source_channel,content_hash FROM entities LIMIT 1").fetchone() == (3, 'legacy', None)
        migrated = schema(conn)
    for backup in (auto, Path(manual['backup_path'])):
        assert backup.is_file() and backup.parent == root
        if os.name != 'nt':
            assert not backup.stat().st_mode & 0o077
        with closing(sqlite3.connect(backup)) as conn:
            assert conn.execute('PRAGMA integrity_check').fetchone() == ('ok',)
            assert conn.execute('SELECT * FROM entities ORDER BY id').fetchall() == original
            assert conn.execute('SELECT * FROM notes').fetchone() == ('개인 메모',)
            assert not conn.execute("SELECT 1 FROM sqlite_master WHERE name='lifecycle_state'").fetchone()
    restored = root / '복구.db'
    shutil.copyfile(auto, restored)
    with closing(KnowledgeGraph(str(restored))) as kg:
        assert kg.lifecycle_backup_path and schema(kg.conn) == migrated
        assert kg.get_entity('0').properties == {'raw': 123456789012345678901}
    assert run('graph', 'migrate', *args) == dict(status='current', backup_path=None)
    assert list(root.glob(db.name + '.pre-lifecycle-*.bak')) == [auto]
    assert run('lifecycle', 'status', *args)['generation'] == 0
    assert run('graph', 'search', '기록', *args)['count'] == 2
    updated = dict(action='update', kind='entity', id='0', type='task', name='수정', properties={})
    assert run('graph', 'write', '-', *args, request=updated)['version'] == 4
    with closing(KnowledgeGraph(str(db))) as kg:
        assert kg.lifecycle_backup_path is None and kg.get_entity('0').name == '수정'
        assert kg.conn.execute("SELECT count(*) FROM entity_fts WHERE entity_fts MATCH '수정'").fetchone()[0] == 1

    broken = root / 'broken.db'
    with closing(sqlite3.connect(broken)) as conn:
        conn.execute('CREATE TABLE entities(id,type,name,properties,created_at,updated_at,version)')
        for command in ('backup', 'migrate'):
            run('graph', command, '--db-path', broken, code=1)
        conn.execute('DROP TABLE entities')
        seed_legacy(conn, 2)
        for ddl in ('PRAGMA application_id=123', 'CREATE TABLE lifecycle_jobs(bad)',
                    'PRAGMA ignore_check_constraints=ON; CREATE TABLE bad(n CHECK(n>0)); INSERT INTO bad VALUES(-1)'):
            conn.executescript(ddl)
            run('graph', 'migrate', '--db-path', broken, code=1)
            assert not list(root.glob('broken.db.*.bak')) and not list(root.glob('.mnemosyne-backup-*'))
            conn.executescript('PRAGMA application_id=0; DROP TABLE IF EXISTS lifecycle_jobs; DROP TABLE IF EXISTS bad')
        conn.execute('CREATE TABLE idx_entities_type(bad)')
        run('graph', 'migrate', '--db-path', broken, code=1)
        assert conn.execute('SELECT * FROM entities ORDER BY id').fetchall() == original
        assert not conn.execute("SELECT 1 FROM sqlite_master WHERE name='lifecycle_state'").fetchone()
        failed, = root.glob('broken.db.pre-lifecycle-*.bak')
        with closing(sqlite3.connect(failed)) as copy:
            assert copy.execute('PRAGMA integrity_check').fetchone() == ('ok',)
        conn.execute('DROP TABLE idx_entities_type')
        assert run('graph', 'migrate', '--db-path', broken)['status'] == 'migrated'
        conn.execute('DROP TRIGGER lifecycle_guard_entities_update')
        run('graph', 'migrate', '--db-path', broken, code=1)
    print('Native migration passed: WAL, concurrent writers, verified restore, app parity and rollback')


def smoke_writes(run, db, expected_schema):
    from mnemosyne.graph import Entity, KnowledgeGraph
    from mnemosyne.graph.lifecycle import LifecycleStore

    def write(req, code=0):
        return run('graph', 'write', '-', '--db-path', db, request=req, code=code)

    def apply(req, code=0):
        return run('lifecycle', 'apply', '-', '--db-path', db, request=req, code=code)

    def inspect(kind, key):
        return run('lifecycle', 'inspect', kind, key, '--db-path', db)

    create = dict(action='create', kind='entity', id='a', type='task', name='시작')
    run('graph', 'write', '-', request=create, code=1)
    write(create, 1)
    apply({'action': 'observe'}, 1)
    assert not db.exists()
    run('graph', 'init', '--db-path', db)
    with closing(sqlite3.connect(db)) as conn:
        assert schema(conn) == expected_schema
        assert conn.execute('PRAGMA journal_mode').fetchone()[0] == 'wal'
    assert write(create)['version'] == 1
    run('graph', 'init', '--db-path', db, code=1)
    write(create, 1)
    write(dict(create, id='b', name='끝'))
    edge = dict(action='create', kind='relation', id='edge', source_id='a', target_id='b', relation_type='next')
    write(dict(edge, target_id='missing'), 1)
    write(edge)
    write(dict(edge, action='update', target_id='a', properties={}), 1)
    update = dict(create, action='update', name='수정', properties={'value': 42},
                  source_content='원문', skip_if_unchanged=True)
    assert write(update)['version'] == 2
    assert write(update)['status'] == 'unchanged'
    assert write(dict(action='update', kind='relation', id='edge', properties={'n': 1}))['version'] == 2
    assert run('graph', 'path', '수정', '끝', '--db-path', db)['path'] == ['a', 'b']
    assert run('graph', 'search', '수정', '--db-path', db)['count'] == 1
    write(dict(create, id='other', source_channel='work-slack'), 1)
    write(dict(update, properties={'tombstoned_at': None}), 1)
    write(b'{"action":', 1)

    token = dict(source_id='s', revision=1, source_version='1', content_hash='a',
                 extractor_version='v1', ontology_version='v1')
    observe = dict(token, action='observe', kind='test', location='app://s', source_channel='test')
    numbers = [10**32, 1e-7, 1.5e-5, 1e16, 1.0, -0.0, '교정']
    node = dict(id='n', type='name', name='제목', properties={'numbers': numbers})
    replace = dict(token, action='replace', job_id='replace', complete=True, entities=[node],
                   relations=[], checkpoint={'cursor': 1})
    path = db.with_suffix('.json')
    path.write_text(json.dumps(observe), encoding='utf-8')
    assert run('lifecycle', 'apply', path, '--db-path', db)['status'] == 'observed'
    apply(dict(replace, complete=False), 1)
    apply(dict(replace, revision=2), 1)
    apply(b'{"action":"replace","value":1e400}', 1)
    raw = json.dumps(replace).replace('1e-07', '1e-7').replace('1.0,', '1.00,').encode()
    result = apply(raw)
    assert result['status'] == 'applied' and result['wiki_dirty']
    apply(dict(replace, entities=[]), 1)
    write(dict(update, id='n'), 1)
    with closing(KnowledgeGraph(str(db))) as kg:
        store = LifecycleStore(kg)
        assert kg.get_entity('a').version == len(kg.get_entity_history('a')) == 2
        assert kg.get_relation('edge').properties == {'n': 1}
        assert store.apply(replace)['applied_generation'] == result['generation']
        assert kg.get_entity('n').properties['numbers'] == numbers
        assert inspect('source', 's') == store.inspect('source', 's')
        assert inspect('relation', 'edge') == store.inspect('relation', 'edge')
        assert run('lifecycle', 'status', '--db-path', db) == store.status()
        kg.add_entity(Entity('hidden', 'task', 'private', {}, '', ''), source_channel='work-slack')
        write(dict(edge, id='hidden-edge', target_id='hidden'), 1)
        write(dict(update, id='hidden'), 1)
        isolated = kg.create_scope('project', 'isolated', source_channel='work-slack')
        write(dict(create, id='isolated', scope_id=isolated.id), 1)
        apply(dict(observe, source_id='isolated', scope_id=isolated.id), 1)

        change = dict(action='archive', target_kind='entity', target_id='n', scope_id=None)
        approval = dict(action='approve', actor='owner', approval_id='old', change=change,
                        expected_generation=store.status()['generation'])
        execute = dict(action='execute', actor='owner', approval_id='old', job_id='commit')
        store.apply(approval)
        write(dict(update, source_content='수정'))
        apply(execute, 1)
        assert kg.get_entity('n') is not None
        approval.update(approval_id='hide', expected_generation=store.status()['generation'])
        execute.update(approval_id='hide')
        assert apply(approval)['status'] == 'approved'
        assert store.apply(approval)['status'] == 'duplicate'
        apply(dict(execute, actor='other'), 1)
        before = store.inspect('entity', 'n')
        kg.conn.execute("""CREATE TRIGGER fail_job BEFORE INSERT ON lifecycle_jobs
                           BEGIN SELECT RAISE(ABORT,'failed completion'); END""")
        kg.conn.commit()
        apply(execute, 1)
        assert store.inspect('entity', 'n') == before and kg.get_entity('n') is not None
        assert kg.conn.execute('SELECT writing FROM lifecycle_state').fetchone()[0] == 0
        kg.conn.execute('DROP TRIGGER fail_job')
        kg.conn.commit()
        with ThreadPoolExecutor(2) as workers:
            attempts = list(workers.map(lambda j: apply(dict(execute, job_id=j), (0, 1)), ['j1', 'j2']))
        assert sum(r is not None for r in attempts) == 1 and kg.get_entity('n') is None
        hidden = next(r for r in attempts if r)
        assert inspect('entity', 'n') == store.inspect('entity', 'n')
        write(dict(create, id='n'), 1)
        restore = dict(change, action='restore', record_id=hidden['record_id'])
        apply(dict(approval, approval_id='show', expected_generation=store.status()['generation'], change=restore))
        show = dict(execute, approval_id='show', job_id='show')
        assert store.apply(show)['record_id'] == apply(show)['record_id']
        assert kg.get_entity('n').properties['numbers'] == numbers
        next_token = dict(token, revision=2, source_version='2', content_hash='deleted')
        store.apply({**observe, **next_token})
        delete = dict(next_token, action='delete', job_id='delete', checkpoint={'cursor': 2})
        apply(dict(delete, checkpoint=None, deletion={'kind': 'explicit'}), 1)
        apply(delete, 1)
        assert apply(dict(delete, deletion={'kind': 'explicit'}))['status'] == 'applied'
        assert kg.get_entity('n') is None
        assert inspect('source', 's') == store.inspect('source', 's')
        checked = [row[0] for row in kg.conn.execute('PRAGMA integrity_check')]
        assert checked == ['ok'], (sqlite3.sqlite_version, checked[:5])
        kg.conn.execute('DROP TRIGGER lifecycle_guard_entities_update')
        kg.conn.commit()
        write(dict(update, source_content='거부'), 1)
        apply(dict(observe, source_id='new'), 1)
        assert kg.get_entity('a').version == 3
    print('Native writes passed: bootstrap, history, isolation, replay, rollback, one-shot approvals, restore, delete')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        smoke(Path(sys.argv[1]).resolve(), Path(temp).resolve())
