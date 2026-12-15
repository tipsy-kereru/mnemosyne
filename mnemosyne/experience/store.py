"""Opt-in collaboration records. Never open the knowledge graph for writing."""

from __future__ import annotations

import hashlib
import json
import sqlite3
import time
from contextlib import closing, contextmanager
from dataclasses import dataclass, replace
from pathlib import Path

from mnemosyne.evidence.provider import (
    AuthorizationDenied, Binding, ProviderConfig, resolve_binding,
)
from mnemosyne.evidence.store import Deadline, StoreUnavailable

OUTCOMES = ("success", "failure", "rejected", "pending")
RELATIONS = ("assigns", "hands_off", "depends_on", "feedback", "verifies", "rejects",
             "revises", "communicates", "propagates_failure")
_APP_ID = 0x4D4E4558  # MNEX


def _json(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def _digest(value):
    return hashlib.sha256(_json(value).encode()).hexdigest()


def text(value, limit=256):
    if (not isinstance(value, str) or not value.strip() or value != value.strip()
            or len(value) > limit or "\x00" in value):
        raise ValueError("invalid or oversized text")
    value.encode("utf-8")
    return value


def _ids(values):
    if not isinstance(values, list) or len(values) > 32:
        raise ValueError("expected at most 32 identifiers")
    return sorted({text(item) for item in values})


def audience(config: ProviderConfig, binding: Binding, peers) -> tuple[str, ...]:
    members = {binding.caller}
    for peer in _ids(peers):
        grant = resolve_binding(replace(config, effective_caller=peer), binding.app_project)
        if grant.scope_id != binding.scope_id:
            raise AuthorizationDenied("unbound", "collaborator outside project")
        members.add(peer)
    return tuple(sorted(members))


@contextmanager
def sidecar(graph: Path, operation: str, deadline: Deadline):
    path = graph.with_name(graph.name + ".experience.db")
    if not path.exists() or (operation != "record" and path.stat().st_size == 0):
        if operation != "record":
            yield None
            return
        try:
            path.touch(mode=0o600, exist_ok=False)
        except FileExistsError:
            pass  # A concurrent recorder created the file; serialize initialization below.
    if path.is_symlink() or not path.is_file() or path.stat().st_nlink != 1:
        raise StoreUnavailable("unsafe_sidecar", "expected a private experience file")
    write = operation in ("record", "feedback", "withdraw")
    uri = path.as_uri() + ("?mode=rw" if write else "?mode=ro")
    with closing(sqlite3.connect(uri, uri=True, timeout=deadline.remaining_ms() / 1000)) as conn:
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA trusted_schema=OFF")
        conn.set_progress_handler(lambda: int(deadline.expired()), 2000)
        with conn:
            conn.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            app_id = conn.execute("PRAGMA application_id").fetchone()[0]
            version = conn.execute("PRAGMA user_version").fetchone()[0]
            if (app_id, version) == (0, 0) and operation == "record" and not conn.execute(
                "SELECT 1 FROM sqlite_master LIMIT 1"
            ).fetchone():
                conn.execute("""CREATE TABLE segments (
                    namespace TEXT NOT NULL, id TEXT NOT NULL, owner TEXT NOT NULL,
                    task TEXT NOT NULL, card TEXT NOT NULL, private TEXT NOT NULL,
                    anchors TEXT NOT NULL, outcome TEXT NOT NULL, updated REAL NOT NULL,
                    withdrawn INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(namespace, id)
                ) WITHOUT ROWID""")
                conn.execute("CREATE INDEX by_owner ON segments(namespace, owner, withdrawn)")
                conn.execute(f"PRAGMA application_id={_APP_ID}")
                conn.execute("PRAGMA user_version=1")
            elif (app_id, version) != (_APP_ID, 1):
                raise StoreUnavailable("unknown_sidecar", "unsupported experience store")
            yield conn


@dataclass
class Records:
    conn: sqlite3.Connection
    graph: sqlite3.Connection
    binding: Binding
    namespace: str
    deadline: Deadline

    def _anchors(self, ids):
        from mnemosyne.graph.knowledge_graph import ISOLATED_SOURCE_CHANNELS

        # Bind to the actual projection, not just an ID that could survive a correction.
        anchors = {}
        for key in ids:
            row = self.graph.execute(
                "SELECT type, name, properties, version, updated_at, source_channel FROM entities "
                "WHERE id=? AND scope_id COLLATE BINARY=?", (key, self.binding.scope_id),
            ).fetchone()
            if row is None or row["source_channel"] in ISOLATED_SOURCE_CHANNELS:
                return None
            props = json.loads(row["properties"] or "{}")
            if not isinstance(props, dict) or "tombstoned_at" in props or props.get("review_required"):
                return None
            anchors[key] = _digest(tuple(row))
        return anchors

    def visible(self, team, *, task=None, summaries_only=False):
        marks = ",".join("?" for _ in team)
        sql = f"""SELECT id, owner, task, card, anchors, outcome, updated,
                   CASE WHEN owner=? THEN private END AS private FROM segments
                   WHERE namespace=? AND owner IN ({marks}) AND withdrawn=0"""
        args = [None if summaries_only else self.binding.caller, self.namespace, *team]
        if task is not None:
            sql += " AND task=?"
            args.append(task)
        for row in self.conn.execute(sql, args):
            self.deadline.check()
            card = json.loads(row["card"])
            if row["owner"] != self.binding.caller and not (
                self.binding.caller in card["members"] and set(card["members"]).issubset(team)
            ):
                continue
            anchors = json.loads(row["anchors"])
            if anchors and self._anchors(anchors) != anchors:
                continue
            if summaries_only:
                yield {"id": row["id"], "owner": row["owner"], "outcome": row["outcome"],
                       "role": card["role"], "event_type": card["event_type"],
                       "brief": card["brief"], "links": card["links"],
                       "entity_ids": tuple(anchors) if row["owner"] == self.binding.caller else ()}
            else:
                yield {**card, "id": row["id"], "owner": row["owner"], "task": row["task"],
                       "outcome": row["outcome"], "updated": row["updated"],
                       "private": json.loads(row["private"]) if row["private"] else {}}

    def record(self, request, team):
        from mnemosyne.extraction.longdoc.security import redact

        owner = self.binding.caller
        task = text(request["task_id"])
        key = "seg:" + _digest([self.namespace, owner, task, text(request["segment_id"])])
        outcome = request.get("outcome", "pending")
        if outcome not in OUTCOMES:
            raise ValueError("invalid outcome")
        card = {k: redact(text(request[k], n)) for k, n in (
            ("role", 64), ("event_type", 64), ("brief", 600),
        )}
        if "trigger" in request or "recommendation" in request:
            card["trigger"] = redact(text(request["trigger"], 256))
            card["recommendation"] = redact(text(request["recommendation"], 400))
        private = {k: redact(text(request[k], n)) for k, n in (
            ("raw", 4096), ("artifact_ref", 512),
        ) if k in request}
        private["segment_id"] = request["segment_id"]
        private["entity_ids"] = _ids(request.get("entity_ids", []))
        anchors = self._anchors(private["entity_ids"])
        if anchors is None:
            raise ValueError("unavailable evidence")
        links = request.get("links", [])
        if not isinstance(links, list) or len(links) > 16:
            raise ValueError("expected at most 16 links")
        if links:
            targets = {r["id"] for r in self.visible(team, task=task)}
            for link in links:
                if (not isinstance(link, dict) or set(link) != {"type", "target"}
                        or link["type"] not in RELATIONS or text(link["target"]) not in targets
                        or link["target"] == key):
                    raise ValueError("invalid link")
        card.update(members=team, links=links, initial_outcome=outcome)
        payload = (_json(card), _json(private), _json(anchors))
        old = self.conn.execute(
            "SELECT card, private, anchors, withdrawn FROM segments WHERE namespace=? AND id=?",
            (self.namespace, key),
        ).fetchone()
        if old:
            if old["withdrawn"] or tuple(old)[:3] != payload:
                raise ValueError("segment ID conflict")
            return {"id": key, "duplicate": True}
        self.conn.execute(
            "INSERT INTO segments(namespace,id,owner,task,card,private,anchors,outcome,updated) "
            "VALUES (?,?,?,?,?,?,?,?,?)",
            (self.namespace, key, owner, task, *payload, outcome, time.time()),
        )
        return {"id": key, "duplicate": False}

    def update(self, operation, request):
        key = text(request["id"])
        where = "WHERE namespace=? AND id=? AND owner=? AND withdrawn=0"
        args = (self.namespace, key, self.binding.caller)
        if operation == "withdraw":
            cursor = self.conn.execute("UPDATE segments SET withdrawn=1 " + where, args)
        else:
            outcome = request["outcome"]
            if outcome not in OUTCOMES or outcome == "pending":
                raise ValueError("invalid feedback")
            cursor = self.conn.execute(
                "UPDATE segments SET updated=CASE WHEN outcome=? THEN updated ELSE ? END, "
                "outcome=? " + where, (outcome, time.time(), outcome, *args),
            )
        if not cursor.rowcount:
            raise ValueError("segment not available")
        return {"id": key}
