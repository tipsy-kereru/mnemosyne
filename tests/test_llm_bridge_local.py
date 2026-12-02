"""MNEMOSYNE_LLM=local: stdlib client for an OpenAI-compatible endpoint (issue #6).

Every server here is a loopback fixture; no SDK, API key or ``claude`` CLI is used,
and a socket guard fails the test on any non-loopback connection.
"""

from __future__ import annotations

import json
import socket
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from mnemosyne.ingest.llm_bridge import LLMBridge
from mnemosyne.ingest.llm_extractor import LLMExtractor

HOSTED_SECRETS = {
    "OPENAI_API_KEY": "sk-hosted-openai-secret",
    "ANTHROPIC_API_KEY": "sk-ant-hosted-secret",
    "Z_AI_API_KEY": "zai-hosted-secret",
    "GOOGLE_API_KEY": "google-hosted-secret",
}


class Fixture:
    """Loopback HTTP server recording requests and answering via ``respond``."""

    def __init__(self, respond):
        self.requests: list[dict] = []
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def _handle(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length).decode("utf-8") if length else ""
                fixture.requests.append(
                    {"path": self.path, "headers": dict(self.headers), "body": body}
                )
                status, headers, payload = respond(self.path, body)
                self.send_response(status)
                for key, value in headers.items():
                    self.send_header(key, value)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            do_GET = do_POST = _handle

            def log_message(self, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def _completion(content: str) -> tuple[int, dict, bytes]:
    payload = {"choices": [{"index": 0, "message": {"role": "assistant", "content": content}}]}
    return 200, {"Content-Type": "application/json"}, json.dumps(payload).encode()


GRAPHS = {
    "daily": {
        "nodes": [
            {"id": "note_angela", "label": "Angela", "type": "person"},
            {"id": "note_catalog", "label": "Spring Catalog", "type": "task"},
        ],
        "edges": [{"source": "note_angela", "target": "note_catalog", "relation": "owns"}],
    },
    "legal": {
        "nodes": [
            {"id": "lease_acme", "label": "Acme Tenant LLC", "type": "party"},
            {"id": "lease_clause_7", "label": "Clause 7 Rent Review", "type": "clause"},
        ],
        "edges": [{"source": "lease_acme", "target": "lease_clause_7", "relation": "bound_by"}],
    },
}


def _extraction_server(path: str, body: str):
    prompt = json.loads(body)["messages"][-1]["content"]
    domain = "legal" if "Domain: legal" in prompt else "daily"
    # Wrapped in a fence like many local models emit; the bridge strips it.
    return _completion("```json\n" + json.dumps(GRAPHS[domain]) + "\n```")


@pytest.fixture
def servers():
    started: list[Fixture] = []

    def start(respond):
        fixture = Fixture(respond)
        started.append(fixture)
        return fixture

    yield start
    for fixture in started:
        fixture.close()


@pytest.fixture(autouse=True)
def offline(monkeypatch):
    """Hosted keys present (must never be sent), no CLI fallback, loopback only."""
    for key in ("MNEMOSYNE_LLM_API_KEY", "MNEMOSYNE_LLM_MODEL", "NO_PROXY", "no_proxy"):
        monkeypatch.delenv(key, raising=False)
    for key, value in HOSTED_SECRETS.items():
        monkeypatch.setenv(key, value)
    monkeypatch.setenv("MNEMOSYNE_LLM", "local")
    monkeypatch.setenv("MNEMOSYNE_LLM_TIMEOUT", "10")

    def no_cli(*args, **kwargs):
        raise AssertionError("local mode must not fall back to the claude CLI")

    monkeypatch.setattr(LLMBridge, "_call_cli", staticmethod(no_cli))
    real_connect = socket.create_connection

    def loopback_only(address, *args, **kwargs):
        assert address[0] in ("127.0.0.1", "localhost", "::1"), f"external traffic to {address}"
        return real_connect(address, *args, **kwargs)

    monkeypatch.setattr(socket, "create_connection", loopback_only)


def _assert_no_hosted_secret(request: dict) -> None:
    dump = json.dumps(request)
    for secret in HOSTED_SECRETS.values():
        assert secret not in dump


@pytest.mark.parametrize(
    ("domain", "text", "labels", "types", "relation", "hint"),
    [
        (
            "daily",
            "Angela owns the spring catalog and reviews it on Fridays.",
            {"Angela", "Spring Catalog"},
            {"person", "task"},
            ("note_angela", "note_catalog", "owns"),
            "task, person, place",
        ),
        (
            "legal",
            "Acme Tenant LLC is bound by clause 7, the annual rent review.",
            {"Acme Tenant LLC", "Clause 7 Rent Review"},
            {"party", "clause"},
            ("lease_acme", "lease_clause_7", "bound_by"),
            "statute, clause, case, party",
        ),
    ],
)
def test_local_extraction(monkeypatch, servers, domain, text, labels, types, relation, hint):
    server = servers(_extraction_server)
    proxy = servers(lambda path, body: (502, {}, b"proxy"))
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", server.url + "/v1/")
    monkeypatch.setenv("MNEMOSYNE_LLM_MODEL", "qwen3-test")
    monkeypatch.setenv("HTTP_PROXY", proxy.url)
    monkeypatch.setenv("http_proxy", proxy.url)

    result = LLMExtractor(LLMBridge()).extract_text(text, source_file="synthetic", domain=domain)

    assert {e.label for e in result.entities} == labels
    assert {e.type for e in result.entities} == types
    assert [(r.source, r.target, r.relation) for r in result.relations] == [relation]
    assert proxy.requests == []
    (request,) = server.requests
    assert request["path"] == "/v1/chat/completions"
    sent = json.loads(request["body"])
    assert sent["model"] == "qwen3-test"
    assert sent["stream"] is False
    assert text in sent["messages"][-1]["content"]
    assert hint in sent["messages"][-1]["content"]
    assert "Authorization" not in request["headers"]
    _assert_no_hosted_secret(request)


def test_base_url_alone_selects_local_over_hosted_keys(monkeypatch):
    monkeypatch.delenv("MNEMOSYNE_LLM")
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", "http://127.0.0.1:9/v1")
    assert LLMBridge().provider == "local"


def test_synthesize_uses_system_and_user_roles(monkeypatch, servers):
    server = servers(lambda path, body: _completion("Angela owns the catalog [entity:1]."))
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", server.url + "/v1")

    assert LLMBridge().synthesize("Who owns the catalog?", context="ctx") == (
        "Angela owns the catalog [entity:1]."
    )
    roles = [m["role"] for m in json.loads(server.requests[0]["body"])["messages"]]
    assert roles == ["system", "user"]


def test_server_error_no_fallback_and_key_redacted(monkeypatch, servers):
    key = "local-secret-key"
    server = servers(lambda path, body: (500, {}, f"boom: bad token {key}".encode()))
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", server.url + "/v1")
    monkeypatch.setenv("MNEMOSYNE_LLM_API_KEY", key)

    bridge = LLMBridge()
    result = bridge.extract("Angela owns the catalog.", schema_hint="", domain="daily")

    assert result["nodes"] == [] and result["edges"] == []
    assert "HTTP 500" in result["error"] and "boom: bad token ***" in result["error"]
    assert key not in result["error"]
    assert server.requests[0]["headers"]["Authorization"] == f"Bearer {key}"
    _assert_no_hosted_secret(server.requests[0])
    assert bridge.synthesize("q", context="c") == ""


def test_unreachable_server_no_fallback(monkeypatch):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", f"http://127.0.0.1:{port}/v1")

    result = LLMBridge().extract("Angela owns the catalog.", schema_hint="", domain="legal")

    assert result["nodes"] == []
    assert f"http://127.0.0.1:{port} unreachable" in result["error"]


def test_redirect_is_not_followed(monkeypatch, servers):
    target = servers(_extraction_server)
    server = servers(lambda path, body: (307, {"Location": target.url + path}, b""))
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", server.url + "/v1")
    monkeypatch.setenv("MNEMOSYNE_LLM_API_KEY", "local-secret-key")

    result = LLMBridge().extract("Angela owns the catalog.", schema_hint="", domain="daily")

    assert "HTTP 307" in result["error"]
    assert target.requests == []


@pytest.mark.parametrize(
    ("respond", "message"),
    [
        (lambda path, body: (200, {}, b"<html>not json</html>"), "non-JSON response"),
        (lambda path, body: (200, {}, b'{"choices": []}'), "no chat completion choices"),
    ],
)
def test_malformed_response(monkeypatch, servers, respond, message):
    server = servers(respond)
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", server.url + "/v1")
    assert message in LLMBridge().extract("x", schema_hint="")["error"]


@pytest.mark.parametrize(
    ("base_url", "message"),
    [
        ("file:///etc/passwd", "must be an http(s) URL"),
        ("http://user:pw@127.0.0.1:9/v1", "must not embed credentials"),
    ],
)
def test_invalid_base_url_rejected_before_connecting(monkeypatch, base_url, message):
    monkeypatch.setenv("MNEMOSYNE_LLM_BASE_URL", base_url)
    monkeypatch.setattr(socket, "create_connection", None)  # any connect attempt errors
    error = LLMBridge().extract("x", schema_hint="")["error"]
    assert message in error and "pw" not in error
