"""Read-only project projections for the point-cloud explorer."""

from __future__ import annotations

import sqlite3

from mnemosyne.evidence.provider import AuthorizationDenied, ProviderConfigError
from mnemosyne.evidence.search import _parse_properties
from mnemosyne.evidence.store import SearchTimeout, StoreUnavailable
from mnemosyne.experience import _session
from mnemosyne.experience.recall import _neighbors
from mnemosyne.experience.store import text
from mnemosyne.graph.cloud import Cloud, build_cloud
from mnemosyne.graph.knowledge_graph import _ISOLATION_PARAMS, _isolation_clause


class ProjectViewError(Exception):
    """Safe to show in the terminal; never includes record data."""


def _label(value: str) -> str:
    return " ".join("".join(c if c.isprintable() else " " for c in value).split())


def _knowledge(conn, scope_id, nodes, edges):
    where = f"scope_id COLLATE BINARY = ? AND {_isolation_clause()}"
    params = (scope_id, *_ISOLATION_PARAMS)
    for key, kind, name, props in conn.execute(
        f"SELECT id, type, name, properties FROM entities WHERE {where} ORDER BY id", params
    ):
        if "tombstoned_at" not in _parse_properties(props):
            nodes.append((f"entity:{key}", _label(kind), _label(name)))
    # Older evidence stores may not have scoped relations. Never infer their scope.
    columns = {row[1] for row in conn.execute("PRAGMA table_info(relations)")}
    if not {"scope_id", "source_channel", "properties"} <= columns:
        return
    for source, target, relation, props in conn.execute(
        f"SELECT source_id, target_id, relation_type, properties FROM relations WHERE {where}", params
    ):
        if "tombstoned_at" not in _parse_properties(props):
            edges.append((f"entity:{source}", f"entity:{target}", _label(relation)))


def _experience(records, team, combined, nodes, edges, details):
    steps = {s["id"]: s for s in records.visible(team, summaries_only=True)}
    visible = {key for key, step in steps.items() if step["owner"] == records.binding.caller}
    if visible and len(visible) < len(steps):
        # Only traverse approved summaries, at most two hops from an owned step.
        links = _neighbors(steps)
        frontier = visible
        for _ in range(2):
            frontier = {other for key in frontier for other, _, _ in links[key]} - visible
            visible.update(frontier)
    for key in sorted(visible):
        step = steps[key]
        nodes.append((key, "@" + _label(step["role"]), _label(step["brief"])))
        details[key] = " · ".join(_label(step[k]) for k in ("owner", "event_type", "outcome"))
        for link in step["links"]:
            if link["target"] in visible:
                edges.append((key, link["target"], link["type"]))
        if combined:
            edges.extend((key, f"entity:{ref}", "supported_by") for ref in step["entity_ids"])


def load_project_cloud(mode: str, *, provider_config, app_project, collaborators=(),
                       expected_store=None) -> Cloud:
    if mode not in ("knowledge", "experience", "combined"):
        raise ProjectViewError("Invalid graph view mode")
    nodes, edges, details = [], [], {}
    try:
        with _session(provider_config, mode, text(app_project), list(collaborators),
                      expected_store) as session:
            snapshot, binding, team, _, records = session
            if mode != "experience":
                _knowledge(snapshot.conn, binding.scope_id, nodes, edges)
            if records is not None:
                _experience(records, team, mode == "combined", nodes, edges, details)
    except (AuthorizationDenied, ProviderConfigError, StoreUnavailable) as exc:
        raise ProjectViewError(f"Project graph unavailable: {exc.reason}") from None
    except SearchTimeout:
        raise ProjectViewError("Project graph read timed out") from None
    except (ValueError, OSError, sqlite3.Error) as exc:
        raise ProjectViewError(f"Cannot read project graph ({type(exc).__name__})") from None
    # Layout can be expensive; release both database snapshots first.
    cloud = build_cloud(nodes, edges)
    cloud.step_details = details
    return cloud
