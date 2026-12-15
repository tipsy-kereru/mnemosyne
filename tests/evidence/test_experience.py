"""Compatibility and authorization boundaries of the opt-in experience path."""

import asyncio
import io
import json
import runpy
import sqlite3
import subprocess
import sys
from contextlib import closing
from functools import partial
from pathlib import Path

import pytest

from mnemosyne.cli import main
from mnemosyne.evidence import evidence_freshness, search_evidence
from mnemosyne.experience import PROVIDER_ENV, execute
from mnemosyne.experience.graph import ProjectViewError, load_project_cloud
from mnemosyne.graph.knowledge_graph import KnowledgeGraph
from mnemosyne.mcp.tools import ToolContext, invoke_tool, tool_names
from mnemosyne.query.chat_store import ChatStore

from .helpers import build_world, grant, lifecycle_source, write_config

APP = "alpha-app"
AGENTS = ("coder", "reviewer", "tester")
STEP = dict(app_project=APP, task_id="t1", segment_id="s1", role="developer",
            event_type="patch", brief="repair budget validation", outcome="success")


@pytest.fixture
def world(tmp_path):
    w = build_world(tmp_path)
    grants = [grant(APP, w.scopes["alpha"], gid=a, caller=a) for a in AGENTS]
    grants.append(grant("beta-app", w.scopes["beta"], caller="coder"))
    for agent in AGENTS:
        write_config(w.root / f"{agent}.json", w.db, grants, caller=agent)
    return w


def call(w, op, agent="coder", **data):
    return execute(w.root / f"{agent}.json", op, {"app_project": APP, **data})


def record(w, agent="coder", **data):
    result = call(w, "record", agent, **{**STEP, **data})
    assert result["status"] == "ok", result
    return result["id"]


def recall(w, agent="coder", query="budget", **data):
    result = call(w, "recall", agent, query=query, **data)
    assert result["status"] == "ok", result
    return result


def link(target, kind="feedback"):
    return [{"type": kind, "target": target}]


def test_pre_lifecycle_graph_sessions_and_citations_survive_without_migration(tmp_path):
    db = tmp_path / "vintage.db"
    with closing(sqlite3.connect(db)) as conn:
        conn.row_factory = sqlite3.Row
        conn.executescript("""
            CREATE TABLE scopes(id TEXT PRIMARY KEY);
            INSERT INTO scopes VALUES ('old');
            CREATE TABLE entities(id TEXT, type TEXT, name TEXT, properties TEXT, updated_at TEXT,
                                  version INTEGER, scope_id TEXT, source_channel TEXT);
            INSERT INTO entities VALUES ('note1','note','예산','{}','2025',7,'old','legacy');
            INSERT INTO entities VALUES ('other','note','예산 전역','{}','2025',1,NULL,'legacy');
        """)
        chat = ChatStore(conn)
        session = chat.create_session("prior-project", "old")
        chat.append_turn(session, "user", "기존 대화", [{"id": "note1"}])
        turns = chat.list_turns(session)
    cfg = write_config(tmp_path / "provider.json", db, [grant(APP, "old")])
    req = {"app_project": APP, "query": "예산"}
    original = db.read_bytes()
    before = search_evidence(cfg, req)
    empty = execute(cfg, "recall", req)
    assert empty["knowledge"] == before["results"]
    assert [r["citation"]["entity_id"] for r in empty["knowledge"]] == ["note1"]
    assert not list(tmp_path.glob("*.experience.db"))
    step = execute(cfg, "record", {**STEP, "brief": "예산 확인", "entity_ids": ["note1"]})
    found = execute(cfg, "recall", req)
    assert found["segments"][0]["id"] == step["id"]
    assert found["knowledge"] == before["results"]
    assert found["knowledge"][0]["citation"]["entity_version"] == 7
    cloud = load_project_cloud("combined", provider_config=cfg, app_project=APP)
    assert cloud.ids == ["entity:note1", step["id"]]
    assert cloud.links[1] == [(0, "supported_by", True)]
    assert db.read_bytes() == original
    with closing(sqlite3.connect(db)) as conn:
        conn.row_factory = sqlite3.Row
        assert ChatStore(conn).list_turns(session) == turns
        assert conn.execute("SELECT name FROM sqlite_master WHERE name LIKE 'lifecycle_%'").fetchall() == []


def test_legacy_readers_and_freshness_do_not_see_experience(world):
    cfg = world.root / "coder.json"
    req = {"app_project": APP}
    before = evidence_freshness(cfg, req)["freshness"]["token"]
    original = world.db.read_bytes()
    key = record(world, raw="PERSONALMARK", artifact_ref="local-only.txt")
    assert recall(world, query="personalmark")["segments"][0]["id"] == key
    assert search_evidence(cfg, {**req, "query": "PERSONALMARK"})["status"] == "no_matches"
    assert evidence_freshness(cfg, req)["freshness"]["token"] == before
    assert world.db.read_bytes() == original
    graph = KnowledgeGraph(str(world.db))
    try:
        assert graph.get_entity("a-decision").name == "Budget approval decision"
        assert graph.get_entity(key) is None
        assert graph.query("search:PERSONALMARK")["results"] == []
    finally:
        graph.close()


def test_owner_only_link_validation_retry_and_retirement(world):
    key = record(world, raw="owner only")
    assert recall(world, "reviewer", collaborators=["coder"])["segments"] == []
    bad = {**STEP, "links": link(key), "share_with": ["coder"]}
    assert call(world, "record", "reviewer", **bad)["status"] == "invalid_request"
    assert call(world, "record", **{**bad, "task_id": "elsewhere"})["status"] == "invalid_request"
    for op, extra in [("feedback", {"outcome": "failure"}), ("withdraw", {})]:
        assert call(world, op, "reviewer", id=key, **extra)["status"] == "invalid_request"
    assert call(world, "feedback", id=key, outcome="failure")["status"] == "ok"
    assert call(world, "record", **STEP, raw="owner only")["duplicate"] is True
    assert recall(world)["segments"][0]["outcome"] == "failure"
    assert call(world, "record", **STEP, raw="rewritten")["status"] == "invalid_request"
    assert call(world, "withdraw", id=key)["status"] == "ok"
    assert call(world, "record", **STEP, raw="owner only")["status"] == "invalid_request"
    assert recall(world)["segments"] == []


def test_v1_backup_restores_wal_records_ownership_and_withdrawals(world, tmp_path):
    side = world.db.with_name(world.db.name + ".experience.db")
    key = record(world, raw="private evidence")
    backup = tmp_path / "experience.backup"
    with closing(sqlite3.connect(side)) as live, closing(sqlite3.connect(backup)) as saved:
        live.execute("PRAGMA journal_mode=WAL")
        assert call(world, "feedback", id=key, outcome="failure")["status"] == "ok"
        retired = record(world, segment_id="retired")
        assert call(world, "withdraw", id=retired)["status"] == "ok"
        live.backup(saved)
        assert saved.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert saved.execute("PRAGMA user_version").fetchone() == (1,)

        # Simulate an incompatible upgrade before any new entries are accepted.
        live.execute("PRAGMA user_version=2")
        for op, fields in (("record", STEP), ("withdraw", {"id": key}), ("recall", {"query": "budget"})):
            denied = call(world, op, **fields)
            assert (denied["status"], denied["reason"]) == ("unavailable", "unknown_sidecar")
        assert live.execute("PRAGMA user_version").fetchone() == (2,)
        saved.backup(live)

    restored = recall(world)["segments"]
    assert [(r["id"], r["outcome"], r["raw"]) for r in restored] == [
        (key, "failure", "private evidence")
    ]
    assert not recall(world, "reviewer", collaborators=["coder"])["segments"]
    assert call(world, "withdraw", "reviewer", id=key)["status"] == "invalid_request"
    assert call(world, "record", **STEP, raw="private evidence")["duplicate"] is True
    assert call(world, "record", **{**STEP, "segment_id": "retired"})["status"] == "invalid_request"


def test_bounded_graph_expansion_never_crosses_a_hidden_intermediate(world):
    a = record(world, share_with=["reviewer", "tester"])
    b = record(world, "reviewer", role="review", event_type="inspect", brief="range error",
               raw="PRIVATEDETAIL", artifact_ref="secret.log", links=link(a, "rejects"),
               share_with=["tester", "coder"])
    c = record(world, "tester", brief="boundary case", links=link(b, "verifies"),
               share_with=["coder", "reviewer"])
    assert not recall(world, collaborators=["reviewer"])["hints"]
    team = ["reviewer", "tester"]
    assert [r["id"] for r in recall(world, collaborators=team, hops=1)["hints"]] == [b]
    result = recall(world, collaborators=team, hops=2)
    assert [(r["id"], r["via"], r["relation"], r["hop"]) for r in result["hints"]] == [
        (b, a, "rejects", 1), (c, b, "verifies", 2),
    ]
    assert "PRIVATEDETAIL" not in json.dumps(result) and "secret.log" not in json.dumps(result)
    assert not recall(world, collaborators=team, query="PRIVATEDETAIL")["segments"]
    assert recall(world, "reviewer", query="PRIVATEDETAIL")["segments"][0]["raw"] == "PRIVATEDETAIL"
    assert not recall(world, app_project="beta-app")["segments"]
    assert call(world, "withdraw", "reviewer", id=b)["status"] == "ok"
    assert not recall(world, collaborators=team)["hints"]


def test_shortcuts_cannot_supply_identity_or_bypass_grants(world):
    for k in ("owner", "caller", "scope_id", "provider_config", "store"):
        assert call(world, "record", **STEP, **{k: "tester"})["status"] == "invalid_request"
    assert call(world, "record", **STEP, share_with=["stranger"])["status"] == "unauthorized"
    assert not list(world.db.parent.glob("*.experience.db"))
    record(world, share_with=["reviewer"])
    cfg = world.root / "coder.json"
    doc = json.loads(cfg.read_text())
    doc["grants"][1]["status"] = "revoked"
    cfg.write_text(json.dumps(doc))
    assert call(world, "recall", query="budget", collaborators=["reviewer"])["status"] == "unauthorized"
    doc["grants"][0]["status"] = "revoked"
    cfg.write_text(json.dumps(doc))
    assert call(world, "recall", query="budget")["status"] == "unauthorized"


def test_distinct_successful_tasks_required_and_failures_decay(world, monkeypatch):
    rule = dict(trigger="budget change", recommendation="check the limit")
    record(world, **rule)
    record(world, segment_id="retry", **rule)
    assert not recall(world)["insights"]
    key = record(world, task_id="t2", **rule)
    insight = recall(world)["insights"][0]
    assert insight["scope"] == "private" and insight["support"] == 2
    assert key in insight["evidence"]
    assert not recall(world, role="auditor")["insights"]
    call(world, "feedback", id=key, outcome="rejected")
    assert not recall(world)["insights"]
    call(world, "feedback", id=key, outcome="success")
    assert recall(world)["insights"][0]["support"] == 2
    import time
    future = time.time() + 365 * 86400
    monkeypatch.setattr(time, "time", lambda: future)
    assert not recall(world)["insights"]


@pytest.mark.parametrize("people,scope", [(AGENTS[:2], "pairwise"), (AGENTS, "subteam")])
def test_derive_scoped_rules_from_repeated_observed_transitions(world, people, scope, monkeypatch):
    monkeypatch.setitem(sys.modules, "networkx", None)
    for task in ("one", "two"):
        first = record(world, task_id=task, share_with=list(people[1:]))
        second = record(world, "reviewer", task_id=task, share_with=[p for p in people if p != "reviewer"],
                        role="auditor", event_type="inspect", links=link(first), raw="HIDDEN")
        if len(people) == 3:
            assert not recall(world, query="patch", collaborators=list(people[1:]))["insights"]
            record(world, "tester", task_id=task, role="tester", event_type="run",
                   share_with=["coder", "reviewer"], links=link(second, "verifies"))
    assert not recall(world, query="patch")["insights"]
    result = recall(world, query="patch", collaborators=list(people[1:]))
    rule = result["insights"][0]
    assert rule["scope"] == scope and rule["support"] == 2
    assert "inspect" in rule["recommendation"] and first in rule["evidence"]
    assert "HIDDEN" not in json.dumps(result)
    call(world, "withdraw", "reviewer", id=second)
    assert not recall(world, query="patch", collaborators=list(people[1:]))["insights"]


def test_anchored_memory_tracks_lifecycle_and_rejects_other_scopes(world):
    for key in ("a-gone", "a-slack", "b-budget", "t-budget", "g-budget", "absent"):
        assert call(world, "record", **STEP, entity_ids=[key])["status"] == "invalid_request"
    for task in ("one", "two"):
        record(world, task_id=task, entity_ids=["a-decision"], trigger="budget",
               recommendation="review decision")
    assert recall(world)["insights"][0]["support"] == 2
    kg = KnowledgeGraph(str(world.db))
    try:
        lifecycle_source(kg, "alpha-meeting", world.scopes["alpha"], "a-decision",
                         "Budget approval decision", revision=2, excerpt="budget rescinded")
    finally:
        kg.close()
    result = recall(world)
    assert not result["segments"] and not result["insights"]
    assert any(r["citation"]["entity_id"] == "a-decision" for r in result["knowledge"])


def test_limits_redaction_and_foreign_file_protection(world):
    side = world.db.with_name(world.db.name + ".experience.db")
    side.write_bytes(b"not an experience database")
    assert call(world, "record", **STEP)["status"] == "unavailable"
    assert side.read_bytes() == b"not an experience database"
    side.unlink()
    token = "ghp_" + "x" * 40
    record(world, raw=token + " " + "z" * 3500)
    assert token.encode() not in side.read_bytes()
    assert "[REDACTED:" in recall(world, max_chars=8192)["segments"][0]["raw"]
    assert recall(world, max_chars=512)["segments"][0]["raw_omitted"]
    for limits in ({"max_chars": 0}, {"hops": True}, {"hops": 3}, {"limit": 100}):
        assert call(world, "recall", query="budget", **limits)["status"] == "invalid_request"


def test_cli_to_mcp_roundtrip_is_explicit_and_bound_to_server_graph(world, capsys, monkeypatch):
    monkeypatch.delenv(PROVIDER_ENV, raising=False)
    assert not any("experience" in name for name in tool_names())
    cfg = world.root / "coder.json"
    monkeypatch.setenv(PROVIDER_ENV, str(cfg))
    monkeypatch.setattr(sys, "stdin", io.StringIO(json.dumps(STEP)))
    main(["experience", "record", "-"])
    key = json.loads(capsys.readouterr().out)["id"]
    ctx = ToolContext.build(str(world.db))
    try:
        req = {"app_project": APP, "query": "budget"}
        data = invoke_tool(ctx, "mnemosyne_experience_recall", req)
        assert data["segments"][0]["id"] == key and data["knowledge"]
        invoke_tool(ctx, "mnemosyne_experience_feedback", {"app_project": APP, "id": key,
                                                           "outcome": "failure"})
        main(["experience", "recall", "--app-project", APP, "--query", "budget"])
        assert json.loads(capsys.readouterr().out)["segments"][0]["outcome"] == "failure"
        main(["experience", "withdraw", "--app-project", APP, "--id", key])
        assert not invoke_tool(ctx, "mnemosyne_experience_recall", req)["segments"]
        write_config(cfg, world.root / "wrong.db", [grant(APP, "other", caller="coder")], "coder")
        assert invoke_tool(ctx, "mnemosyne_experience_recall", req)["reason"] == "store_mismatch"
    finally:
        ctx.close()


@pytest.mark.parametrize("template,tool", [("claude", "Write"), ("codex", "edit")])
def test_post_tool_capture_is_private_pending_and_opt_in(world, monkeypatch, template, tool):
    script = Path(__file__).parents[2] / "mnemosyne/hooks/templates" / f"{template}-post-tool.py"
    event = {"session_id": "session", "tool_use_id": "call1", "tool_name": tool,
             "tool_input": {"file_path": "src/budget.py", "content": "PRIVATEFILE"}}
    adds = []

    def dispatch(command, **kwargs):
        if command[1] == "add":
            adds.append(command[2])
        else:
            monkeypatch.setattr(sys, "stdin", io.StringIO(kwargs["input"].decode()))
            main(command[1:])

    monkeypatch.setattr(subprocess, "run", dispatch)
    monkeypatch.setenv(PROVIDER_ENV, str(world.root / "coder.json"))
    monkeypatch.delenv("MNEMOSYNE_EXPERIENCE_PROJECT", raising=False)
    monkeypatch.setattr(sys, "stdin", io.StringIO(json.dumps(event)))
    runpy.run_path(str(script), run_name="__main__")
    assert not recall(world)["segments"]
    monkeypatch.setenv("MNEMOSYNE_EXPERIENCE_PROJECT", APP)
    monkeypatch.setattr(sys, "stdin", io.StringIO(json.dumps(event)))
    runpy.run_path(str(script), run_name="__main__")
    assert adds == ["src/budget.py"] * 2
    segment = recall(world)["segments"][0]
    assert segment["outcome"] == "pending" and segment["artifact_ref"] == "src/budget.py"
    assert "PRIVATEFILE" not in json.dumps(segment)


def test_project_view_scopes_both_graphs_and_hides_private_fields(world):
    cfg = world.root / "coder.json"
    view = partial(load_project_cloud, provider_config=cfg, app_project=APP)
    assert not view("experience").ids
    assert not list(world.db.parent.glob("*.experience.db"))
    with closing(sqlite3.connect(world.db)) as conn:
        conn.executemany(
            """INSERT INTO relations(id,source_id,target_id,relation_type,created_at,scope_id,source_channel)
               VALUES (?, 'a-budget', ?, ?, '2026', ?, ?)""",
            [("r1", "a-risk", "mentions", world.scopes["alpha"], "legacy"),
             ("r2", "a-risk", "wrong-scope", world.scopes["beta"], "legacy"),
             ("r3", "a-risk", "isolated", world.scopes["alpha"], "work-slack"),
             ("r4", "a-gone", "hidden", world.scopes["alpha"], "legacy")],
        )
        conn.commit()
    knowledge = view("knowledge")
    assert set(knowledge.ids) == {"entity:a-budget", "entity:a-risk", "entity:a-decision"}
    assert knowledge.edge_count == 1
    first = record(world, share_with=["reviewer"], entity_ids=["a-decision"],
                   raw="PRIVATE_RAW", artifact_ref="PRIVATE_PATH")
    second = record(world, "reviewer", share_with=["coder"], links=link(first),
                    entity_ids=["a-budget"], brief="Review notes", raw="REVIEWER_RAW")
    third = record(world, "reviewer", segment_id="again", share_with=["coder"],
                   links=link(second), brief="Follow-up")
    record(world, "reviewer", segment_id="distant", share_with=["coder"], links=link(third))
    record(world, "reviewer", segment_id="private")
    assert view("experience").ids == [first]
    peers = ["reviewer"]
    cloud = view("combined", collaborators=peers)
    assert set(cloud.ids) == {*knowledge.ids, first, second, third}
    assert cloud.edge_count == 4
    assert all(marker not in repr(cloud) for marker in ("PRIVATE_RAW", "PRIVATE_PATH", "REVIEWER_RAW"))
    assert cloud.links[cloud.ids.index("entity:a-decision")] == [
        (cloud.ids.index(first), "supported_by", False)
    ]
    assert call(world, "withdraw", "reviewer", id=second)["status"] == "ok"
    assert view("experience", collaborators=peers).ids == [first]
    kg = KnowledgeGraph(str(world.db))
    try:
        lifecycle_source(kg, "alpha-meeting", world.scopes["alpha"], "a-decision",
                         "Budget approval decision", revision=2, excerpt="changed")
    finally:
        kg.close()
    assert not view("combined", collaborators=peers).step_details


def test_scoped_view_rejects_missing_authority_and_override(world, monkeypatch):
    monkeypatch.delenv(PROVIDER_ENV, raising=False)
    with pytest.raises(SystemExit, match="--app-project"):
        main(["graph", "view", "--mode", "combined"])
    with pytest.raises(SystemExit, match="provider_config_missing"):
        main(["graph", "view", "--app-project", APP, "--mode", "experience"])
    cfg = world.root / "coder.json"
    with pytest.raises(ProjectViewError, match="unbound"):
        load_project_cloud("combined", provider_config=cfg, app_project=APP, collaborators=["other"])
    with pytest.raises(SystemExit, match="store_mismatch"):
        main(["graph", "view", "--app-project", APP, "--provider-config", str(cfg),
              "--db-path", str(world.root / "different.db")])
    assert not (world.root / "different.db").exists()


def test_switch_graphs_search_reload_and_close_on_revocation(world):
    from textual.widgets import Input, Static

    from mnemosyne.graph.view import GraphViewApp

    cfg = world.root / "coder.json"
    loader = partial(load_project_cloud, provider_config=cfg, app_project=APP)
    key = record(world, entity_ids=["a-decision"], brief="캐시 검증")

    async def scenario():
        app = GraphViewApp(loader("knowledge"), loader=loader)
        async with app.run_test(size=(120, 36)) as pilot:
            await pilot.press("f2", "slash", *"coder", "enter")
            assert app.cloud.ids == [key] and app.view.selected == 0
            assert "coder · patch · success" in str(app.query_one("#detail", Static).render())
            await pilot.press("tab", "f3")
            assert app.view.focus_type is None and app.view.selected is None
            assert not app.query_one("#search", Input).value
            await pilot.press("slash", *"patch", "enter")
            assert "supported_by" in str(app.query_one("#detail", Static).render())
            await pilot.click("#knowledge")
            assert app.graph_mode == "knowledge" and key not in app.cloud.ids
            await pilot.press("f2")
            call(world, "withdraw", id=key)
            await pilot.press("f5")
            assert not app.cloud.ids and "No visible experience" in str(app.query_one("#summary").render())
            await pilot.press("f1")
            assert "entity:a-budget" in app.cloud.ids
            write_config(cfg, world.db, [grant(APP, world.scopes["alpha"], status="revoked",
                                               caller="coder")], "coder")
            await pilot.press("f3")
        assert "revoked" in app.return_value

    asyncio.run(scenario())
