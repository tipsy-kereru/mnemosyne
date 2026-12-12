"""Local, opt-in experience API. Provider and graph identity are never request fields."""

from __future__ import annotations

import json
import sqlite3
from contextlib import contextmanager, nullcontext
from pathlib import Path

from mnemosyne.evidence.provider import (
    AuthorizationDenied, ProviderConfigError, load_provider_config, resolve_binding,
)
from mnemosyne.evidence.search import InvalidRequest, _bounded_int, _scoped_read, parse_request
from mnemosyne.evidence.store import (
    Deadline, SearchTimeout, StoreUnavailable, check_schema, close_snapshot, open_snapshot,
    verify_unchanged,
)
from mnemosyne.experience.store import OUTCOMES, RELATIONS, Records, audience, sidecar, text

PROVIDER_ENV = "MNEMOSYNE_EXPERIENCE_PROVIDER_CONFIG"
_TEXT = {"type": "string", "minLength": 1}
_IDS = {"type": "array", "items": _TEXT, "maxItems": 32}
_LINK = {
    "type": "object", "required": ["type", "target"], "additionalProperties": False,
    "properties": {"type": {"enum": list(RELATIONS)}, "target": _TEXT},
}


def _schema(required, **fields):
    return {"type": "object", "properties": {"app_project": _TEXT, **fields},
            "additionalProperties": False, "required": ["app_project", *required]}


SCHEMAS = {
    "record": _schema(
        ["task_id", "segment_id", "role", "event_type", "brief"],
        task_id=_TEXT, segment_id=_TEXT, role=_TEXT, event_type=_TEXT,
        brief={**_TEXT, "description": "Shareable summary, never the raw transcript."},
        raw=_TEXT, artifact_ref=_TEXT, entity_ids=_IDS, share_with=_IDS,
        links={"type": "array", "items": _LINK, "maxItems": 16},
        outcome={"enum": list(OUTCOMES)}, trigger=_TEXT, recommendation=_TEXT,
    ),
    "feedback": _schema(["id", "outcome"], id=_TEXT,
                        outcome={"enum": [o for o in OUTCOMES if o != "pending"]}),
    "withdraw": _schema(["id"], id=_TEXT),
    "recall": _schema(
        ["query"], query=_TEXT, collaborators=_IDS, role=_TEXT,
        hops={"type": "integer", "minimum": 1, "maximum": 2},
        max_chars={"type": "integer", "minimum": 512, "maximum": 16384},
        limit={"type": "integer", "minimum": 1, "maximum": 20},
    ),
}


@contextmanager
def _session(provider_config, operation, app, peers, expected_store):
    """Bind one fresh graph snapshot and its optional sidecar to the same authority."""
    from mnemosyne.graph.knowledge_graph import ISOLATED_SOURCE_CHANNELS

    config = load_provider_config(provider_config)
    binding = resolve_binding(config, app)
    if expected_store is not None and Path(expected_store).resolve() != binding.store_path.resolve():
        raise AuthorizationDenied("store_mismatch", "provider and server stores differ")
    team = audience(config, binding, peers)
    deadline = Deadline(2000)
    snapshot = open_snapshot(binding.store_path, deadline)
    try:
        graph = snapshot.conn
        if operation != "recall":
            check_schema(graph)
        scope = graph.execute("SELECT * FROM scopes WHERE id=?", (binding.scope_id,)).fetchone()
        if scope is None or dict(scope).get("source_channel") in ISOLATED_SOURCE_CHANNELS:
            raise StoreUnavailable("scope_unavailable", "scope not available")
        namespace = json.dumps([app, binding.scope_id, dict(scope).get("created_at")])
        store = nullcontext(None) if operation == "knowledge" else sidecar(
            snapshot.path, operation, deadline
        )
        with store as conn:
            records = Records(conn, graph, binding, namespace, deadline) if conn else None
            yield snapshot, binding, team, deadline, records
            verify_unchanged(snapshot)
            deadline.check()
    finally:
        close_snapshot(snapshot)


def _run(provider_config, operation, request, expected_store):
    schema = SCHEMAS[operation]
    if (not isinstance(request, dict) or request.keys() - schema["properties"].keys()
            or not request.keys() >= set(schema["required"])):
        raise ValueError("unexpected or missing fields")
    app = text(request["app_project"])
    if operation == "recall":
        query = parse_request({"app_project": app, "query": request["query"],
                               "limit": request.get("limit", 5)}, with_query=True)
        role = text(request["role"], 64) if "role" in request else None
        hops = _bounded_int(request, "hops", 0, 1, 2)
        budget = _bounded_int(request, "max_chars", 4096, 512, 16384)
    peers = request.get("share_with", request.get("collaborators", []))
    with _session(provider_config, operation, app, peers, expected_store) as session:
        snapshot, binding, team, deadline, records = session
        if operation == "recall":
            from mnemosyne.experience.recall import recall

            knowledge = _scoped_read(snapshot, binding, query, deadline).results
            result = recall(records, team, query.terms, role, hops, budget)
            return {**result, "knowledge": knowledge, "cacheable": False}
        if records is None:
            raise ValueError("segment not available")
        if operation == "record":
            return records.record(request, team)
        return records.update(operation, request)


def execute(provider_config, operation, request, *, expected_store=None):
    """Execute one operation against a freshly authorized, exact project scope."""
    response = {"contract": "mnemosyne.experience/1", "operation": operation}
    try:
        if operation not in SCHEMAS:
            raise ValueError("unknown operation")
        result = _run(provider_config, operation, request, expected_store)
    except (ProviderConfigError, AuthorizationDenied) as exc:
        return {**response, "status": "unauthorized", "reason": exc.reason}
    except StoreUnavailable as exc:
        return {**response, "status": "unavailable", "reason": exc.reason}
    except SearchTimeout:
        return {**response, "status": "timeout", "reason": "deadline_exceeded"}
    except sqlite3.Error as exc:
        if getattr(exc, "sqlite_errorcode", None) == sqlite3.SQLITE_INTERRUPT:
            return {**response, "status": "timeout", "reason": "deadline_exceeded"}
        return {**response, "status": "unavailable", "reason": "store_error"}
    except OSError:
        return {**response, "status": "unavailable", "reason": "store_error"}
    except (ValueError, InvalidRequest, KeyError):
        return {**response, "status": "invalid_request", "reason": "invalid_or_unavailable_record"}
    return {**response, "status": "ok", **result}
