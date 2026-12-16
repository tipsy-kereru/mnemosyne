"""Exercise a relocated release executable without Python/toolchain paths."""

from __future__ import annotations

import argparse
import json
import os
import socket
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# Synthetic inputs and the graphs a loopback OpenAI-compatible fixture returns.
LOCAL_LLM_CASES = {
    "daily": (
        "Angela owns the spring catalog and reviews it on Fridays.",
        {
            "nodes": [
                {"id": "smoke_angela", "label": "Angela Smoke", "type": "person"},
                {"id": "smoke_catalog", "label": "Spring Catalog Smoke", "type": "task"},
            ],
            "edges": [{"source": "smoke_angela", "target": "smoke_catalog", "relation": "owns"}],
        },
    ),
    "legal": (
        "Acme Tenant LLC is bound by clause 7, the annual rent review.",
        {
            "nodes": [
                {"id": "smoke_acme", "label": "Acme Tenant Smoke", "type": "party"},
                {"id": "smoke_clause", "label": "Clause 7 Smoke", "type": "clause"},
            ],
            "edges": [{"source": "smoke_acme", "target": "smoke_clause", "relation": "bound_by"}],
        },
    ),
}
HOSTED_KEYS = {
    "OPENAI_API_KEY": "smoke-hosted-openai",
    "ANTHROPIC_API_KEY": "smoke-hosted-anthropic",
    "Z_AI_API_KEY": "smoke-hosted-zai",
    "GOOGLE_API_KEY": "smoke-hosted-google",
}


def smoke_local_llm(run, root: Path) -> str:
    """Daily/legal extraction through MNEMOSYNE_LLM=local against a loopback server."""
    requests: list[dict] = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"])).decode("utf-8")
            requests.append({"path": self.path, "headers": dict(self.headers), "body": body})
            prompt = json.loads(body)["messages"][-1]["content"]
            domain = "legal" if "Domain: legal" in prompt else "daily"
            content = json.dumps(LOCAL_LLM_CASES[domain][1])
            payload = json.dumps({"choices": [{"message": {"content": content}}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    local = {
        **HOSTED_KEYS,
        "MNEMOSYNE_LLM": "local",
        "MNEMOSYNE_LLM_BASE_URL": f"http://127.0.0.1:{server.server_address[1]}/v1",
        "MNEMOSYNE_LLM_MODEL": "smoke-model",
        "MNEMOSYNE_LLM_TIMEOUT": "20",
    }
    try:
        for domain, (text, graph) in LOCAL_LLM_CASES.items():
            wiki = root / f"wiki-{domain}"
            before = len(requests)
            result = json.loads(
                run(
                    "ingest", "add", "--text", text, "--domain", domain,
                    "--db-path", root / f"local-{domain}.db", "--wiki-root", wiki,
                    extra_env=local,
                )
            )
            assert (result["entities_added"], result["relations_added"]) == (2, 1), result
            pages = "\n".join(
                Path(p).read_text(encoding="utf-8") for p in result["wiki_paths"] if p.endswith(".md")
            )
            for node in graph["nodes"]:
                assert node["label"] in pages, (node, result["wiki_paths"])
            (request,) = requests[before:]
            sent = json.loads(request["body"])
            assert request["path"] == "/v1/chat/completions", request["path"]
            assert sent["model"] == "smoke-model", sent["model"]
            assert text in sent["messages"][-1]["content"]
            assert "Authorization" not in request["headers"], request["headers"]
            assert not any(key in json.dumps(request) for key in HOSTED_KEYS.values())
    finally:
        server.shutdown()
        server.server_close()

    # Server down: nothing extracted, no hosted/`claude` fallback, failure reported.
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        closed = sock.getsockname()[1]
    stdout, stderr = run(
        "ingest", "add", "--text", LOCAL_LLM_CASES["daily"][0], "--domain", "daily",
        "--db-path", root / "local-down.db", "--no-wiki",
        extra_env={**local, "MNEMOSYNE_LLM_BASE_URL": f"http://127.0.0.1:{closed}/v1"},
        stderr=True,
    )
    result = json.loads(stdout)
    assert (result["entities_added"], result["relations_added"]) == (0, 0), result
    assert f"127.0.0.1:{closed} unreachable" in stderr, stderr
    assert "claude" not in stderr.lower(), stderr
    assert not any(key in stdout + stderr for key in HOSTED_KEYS.values())
    return "daily+legal extraction via loopback server passed; server-down fails closed"


def smoke(binary: Path, version: str) -> None:
    with tempfile.TemporaryDirectory(prefix="mnemosyne-binary-smoke-") as temporary:
        root = Path(temporary)
        environment = {**os.environ, "HOME": temporary, "USERPROFILE": temporary}
        environment.pop("PYTHONPATH", None)
        environment.pop("PYTHONHOME", None)
        if os.name == "nt":
            windows = Path(os.environ["SystemRoot"])
            environment["PATH"] = os.pathsep.join(map(str, [windows / "System32", windows]))
        else:
            environment["PATH"] = "/usr/bin:/bin"

        def run(*arguments, request=None, expected=0, extra_env=None, stderr=False):
            result = subprocess.run(
                [str(binary), *map(str, arguments)],
                input=None if request is None else json.dumps(request),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",  # OS error text in logs may use the console code page
                cwd=root,
                env={**environment, **(extra_env or {})},
                timeout=60,
            )
            if result.returncode != expected:
                raise RuntimeError(
                    f"{arguments}: exit {result.returncode}, expected {expected}\n"
                    f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
                )
            if stderr:
                return result.stdout.strip(), result.stderr
            return result.stdout.strip()

        actual_version = run("--version")
        assert actual_version == f"mnemosyne {version}", actual_version
        run("--help")
        # A successful import alone does not prove that the extension can run.
        (root / "probe.md").write_text("# Packaged wiki", encoding="utf-8")
        native = run(
            "-c",
            "import json, mnemosyne_core as core; from pathlib import Path; "
            "assert core.LIFECYCLE_FORMAT == 2 and core.SQLITE_DRIVER_FORMAT == 1 and core.PROJECTION_FORMAT == 3; "
            "assert core.GRAPH_READ_FORMAT == 2; "
            "from mnemosyne.graph.knowledge_graph import KnowledgeGraph; "
            "kg=KnowledgeGraph(':memory:'); "
            "assert kg._read_graph is core.read_graph and kg.get_stats()['entities']==0; "
            "from importlib.util import find_spec; assert find_spec('networkx') is None; "
            "kg._read_graph=None; assert kg.get_stats()['connected_components']==0; "
            "assert kg.query('path:a,b')['error']=='Entity not found'; kg.close(); "
            "print(json.dumps([Path(p).name for p in core.glob_markdown('.', False)]))",
        )
        assert json.loads(native) == ["probe.md"], native
        run(
            "-c",
            "import socket, ssl, sqlite3, hashlib, ctypes, mnemosyne_core; "
            "import mcp.server.fastmcp; "
            "ssl.create_default_context(); "
            "s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); "
            "s.settimeout(5); s.bind(('127.0.0.1', 0)); "
            "s.sendto(b'packaged-socket', s.getsockname()); "
            "assert s.recv(64)==b'packaged-socket'; s.close(); "
            "db=sqlite3.connect(':memory:'); "
            "db.execute('CREATE VIRTUAL TABLE smoke USING fts5(text)'); "
            "db.execute(\"INSERT INTO smoke VALUES ('packaged sqlite')\"); "
            "assert db.execute(\"SELECT count(*) FROM smoke WHERE smoke MATCH 'packaged'\").fetchone()[0]==1; "
            "db.close(); print('socket/TLS/SQLite FTS5/ctypes/Rust/MCP imports passed')",
        )
        db = root / "knowledge.db"
        wiki = root / "wiki"

        def token(revision, content):
            return {
                "source_id": "meeting:binary-smoke",
                "revision": revision,
                "source_version": str(revision),
                "content_hash": content,
                "extractor_version": "1",
                "ontology_version": "1",
            }

        def apply(request, expected=0):
            return run(
                "lifecycle", "apply", "-", "--db-path", db, request=request, expected=expected
            )

        def observe(revision, content):
            apply(
                {
                    **token(revision, content),
                    "action": "observe",
                    "location": "app://meeting/binary-smoke",
                    "kind": "meeting",
                    "scope_id": None,
                    "source_channel": "meeting",
                }
            )

        def replacement(revision, content, value, job):
            return {
                **token(revision, content),
                "action": "replace",
                "job_id": job,
                "complete": True,
                "checkpoint": {"cursor": revision},
                "entities": [
                    {
                        "id": "project:binary-smoke",
                        "type": "project",
                        "name": "Binary Smoke",
                        "properties": {"status": value},
                    }
                ],
                "relations": [],
            }

        observe(1, "A")
        apply(replacement(1, "A", "planned", "job-1"))
        observe(2, "B")
        apply(replacement(2, "B", "active", "job-2"))
        observe(3, "A")
        apply(replacement(2, "B", "stale", "late-job-2"), expected=1)
        apply(replacement(3, "A", "planned", "job-3"))
        path = json.loads(run("graph", "query", "path:Binary Smoke,Binary Smoke", "--db-path", db))
        assert path["path"] == ["project:binary-smoke"] and path["length"] == 0, path
        run("lifecycle", "rebuild", "--db-path", db, "--wiki-root", wiki)
        # A second publication also exercises replacement of an existing index.
        run("lifecycle", "rebuild", "--db-path", db, "--wiki-root", wiki)
        state = json.loads(run("lifecycle", "status", "--db-path", db))
        assert state["wiki_dirty"] is False, state
        text = (wiki / "index.md").read_text(encoding="utf-8")
        assert '"status": "planned"' in text and '"status": "stale"' not in text, text
        local_llm = smoke_local_llm(run, root)
        print(
            json.dumps(
                {
                    "version": actual_version,
                    "native_runtime": "passed",
                    "lifecycle": "A->B->A, stale rejection, wiki replacement passed",
                    "local_llm": local_llm,
                    "state": state,
                }
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--version", required=True)
    arguments = parser.parse_args()
    smoke(arguments.binary.resolve(), arguments.version)
