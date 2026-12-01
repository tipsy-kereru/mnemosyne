"""Tests for ``mnemosyne graph view``: cloud loading, drawing, picking, and the TUI."""

from __future__ import annotations

import asyncio

from mnemosyne.graph.cloud import Camera, build_cloud, load_cloud, pick, render, search
from mnemosyne.graph.knowledge_graph import Entity, KnowledgeGraph, Relation


def _entity(entity_id, entity_type, name):
    return Entity(id=entity_id, type=entity_type, name=name, properties={},
                  created_at="", updated_at="")


def _relation(rel_id, source, target, rel_type="uses"):
    return Relation(id=rel_id, source_id=source, target_id=target,
                    relation_type=rel_type, properties={}, created_at="")


def _sample_cloud():
    entities = [("n1", "note", "Alpha note"), ("n2", "note", "alpha"),
                ("n3", "note", "Beta alpha"), ("p1", "person", "고승원"),
                ("t1", "task", "Ship it")]
    relations = [("n1", "p1", "mentions"), ("n2", "n1", "related_to"),
                 ("n3", "n1", "related_to"), ("t1", "p1", "assigned_to")]
    return build_cloud(entities, relations)


def test_load_cloud_hides_isolated_channels(tmp_path):
    kg = KnowledgeGraph(str(tmp_path / "kg.db"))
    try:
        kg.add_entity(_entity("a", "note", "visible"), source_channel="cli")
        kg.add_entity(_entity("b", "note", "also visible"), source_channel="cli")
        kg.add_entity(_entity("s", "note", "private slack"), source_channel="work-slack")
        kg.add_relation(_relation("r1", "a", "b"), source_channel="cli")
        kg.add_relation(_relation("r2", "a", "s"), source_channel="cli")
        kg.add_relation(_relation("r3", "b", "a", "leak"), source_channel="work-slack")
        cloud = load_cloud(kg.get_read_conn())
    finally:
        kg.close()

    assert sorted(cloud.names) == ["also visible", "visible"]
    assert cloud.edge_count == 1
    assert all(rel != "leak" for links in cloud.links for _, rel, _ in links)


def test_layout_is_deterministic():
    assert _sample_cloud().positions == _sample_cloud().positions


def test_rows_fill_exact_width_with_wide_labels():
    from rich.cells import cell_len

    cloud = _sample_cloud()
    person = cloud.names.index("고승원")
    frame = render(cloud, Camera(), 60, 20, selected=person)
    assert len(frame.rows) == 20
    for row in frame.rows:
        assert sum(cell_len(text) for text, _, _ in row) == 60
    assert any("고승원" in text for row in frame.rows for text, _, _ in row)


def test_pick_finds_drawn_node():
    cloud = _sample_cloud()
    frame = render(cloud, Camera(), 80, 30)
    target = cloud.names.index("Ship it")
    u, v, _ = frame.proj[target]
    assert pick(cloud, frame, u // 2, v // 4) == target
    assert pick(cloud, frame, u // 2, v // 4, focus_type="note") != target


def test_search_ranks_exact_then_prefix_then_substring():
    cloud = _sample_cloud()
    names = [cloud.names[i] for i in search(cloud, "ALPHA")]
    assert names == ["alpha", "Alpha note", "Beta alpha"]
    assert [cloud.names[i] for i in search(cloud, "   ")] == [
        "Alpha note", "고승원", "alpha", "Beta alpha", "Ship it"]  # blank: busiest first
    assert search(cloud, "alpha", "person") == []
    assert [cloud.names[i] for i in search(cloud, "", "task")] == ["Ship it"]


def test_app_entity_list_search_browse_and_type_filter():
    from textual.widgets import OptionList

    from mnemosyne.graph.view import GraphViewApp

    async def scenario():
        app = GraphViewApp(_sample_cloud())
        async with app.run_test(size=(140, 44)) as pilot:
            results = app.query_one("#results", OptionList)
            assert results.option_count == 5  # blank search lists every entity
            await pilot.press("slash", *"alpha")
            assert results.option_count == 3
            await pilot.press("enter")  # pick the best match and move into the list
            assert app.cloud.names[app.view.selected] == "alpha"
            await pilot.press("down")  # browsing previews each entity
            assert app.cloud.names[app.view.selected] == "Alpha note"
            assert "Alpha note" in str(app.query_one("#detail").render())
            await pilot.press("escape")  # back to the cloud, selection kept
            assert app.view.has_focus and app.view.selected is not None
            await pilot.press("tab", "tab", "tab")  # note -> person -> task
            assert app.view.focus_type == "task"
            assert results.option_count == 0  # "alpha" matches no task
            await pilot.press("escape")
            assert app.view.selected is None
            await pilot.press("q")

    asyncio.run(scenario())
