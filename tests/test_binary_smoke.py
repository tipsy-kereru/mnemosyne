"""Integration checks for the native release asset, with no tools on PATH."""

import json
import os
from pathlib import Path
import subprocess

import pytest


@pytest.fixture
def native(tmp_path):
    name = 'mnemosyne.exe' if os.name == 'nt' else 'mnemosyne'
    binary = Path(os.environ.get('MNEMOSYNE_BINARY', Path('build') / name)).resolve()
    if not binary.is_file() and 'MNEMOSYNE_BINARY' not in os.environ:
        pytest.skip('build with scripts/build_binary.sh first')
    assert binary.stat().st_size <= 100 * 1024 * 1024
    env = {k: v for k, v in os.environ.items() if not k.startswith(('PYTHON', 'MNEMOSYNE_'))}
    env.update(PATH='', HOME=str(tmp_path), USERPROFILE=str(tmp_path), PYTHONHOME=str(tmp_path / 'missing'))

    def run(*args, stdin=''):
        return subprocess.run([binary, *args], cwd=tmp_path, env=env, input=stdin, text=True,
                              capture_output=True, check=True, timeout=15).stdout

    return run


def test_configured_graph_and_mcp(native, tmp_path):
    db = tmp_path / 'configured graph.db'
    native('graph', 'init', '--db-path', db)
    native('config', 'set', 'graph.db_path', db)
    assert json.loads(native('graph', 'stats'))['entities'] == 0
    requests = [
        dict(id=1, method='initialize', params=dict(protocolVersion='2024-11-05', capabilities={},
                                                    clientInfo=dict(name='test', version='1'))),
        dict(method='notifications/initialized'),
        dict(id=2, method='tools/list'),
        dict(id=3, method='tools/call', params=dict(name='mnemosyne_stats', arguments={})),
    ]
    lines = ''.join(json.dumps(dict(jsonrpc='2.0', **r)) + '\n' for r in requests)
    replies = [json.loads(line)['result'] for line in native('mcp', 'serve', stdin=lines).splitlines()]
    assert 'mnemosyne_chat' in {tool['name'] for tool in replies[1]['tools']}
    assert not replies[2].get('isError') and replies[2]['content']


def test_obsidian_preview_does_not_write(native, tmp_path):
    db = tmp_path / 'preview.db'
    vault = tmp_path / 'vault'
    vault.mkdir()
    (vault / 'note.md').write_text('TODO: Review budget', encoding='utf-8')
    native('graph', 'init', '--db-path', db)
    raw = tmp_path / 'raw'
    native('sync', 'obsidian', vault, '--db-path', db, '--raw-root', raw, '--dry-run')
    assert not (raw / 'note.md').exists()
    assert json.loads(native('graph', 'stats', '--db-path', db))['entities'] == 0
