"""
Integration tests for Rust core (mnemosyne-core).

These tests verify that the Rust implementation correctly interfaces
with Python and produces equivalent results to the Python implementation.
"""

import os
import shutil
import tempfile
from pathlib import Path

import pytest

import mnemosyne_core
from mnemosyne.evidence import evidence_freshness, provider, search_evidence
from mnemosyne.experience import execute
from mnemosyne.experience.graph import ProjectViewError, load_project_cloud
from mnemosyne.wiki import llm_wiki
from tests.evidence.helpers import CALLER, build_world, grant, write_config


def test_grant_rotation_matches_python_on_every_entrypoint(tmp_path, monkeypatch):
    world = build_world(tmp_path)
    alpha, beta = world.scopes["alpha"], world.scopes["beta"]
    app = "alpha-app"
    request = {"app_project": app, "query": "budget"}
    prior = grant(app, alpha, "old", "revoked")
    active = [grant(app, beta, "z"), grant(app, beta, "a")]
    for grants, reason in [
        ([grant(app, alpha, caller="another"), grant("ａlpha-app", alpha)], "unbound"),
        ([prior], "revoked"),
        ([prior, *active], None),
        ([*active, grant(app, alpha)], "ambiguous"),
        ([grant(app, beta, "z", "revoked")], "revoked"),
    ]:
        write_config(world.config, world.db, grants)
        config = provider.load_provider_config(world.config)
        if reason:
            with pytest.raises(PermissionError, match=f"^{reason}$"):
                mnemosyne_core.resolve_grants(CALLER, app, config.grants)
        else:
            assert mnemosyne_core.resolve_grants(CALLER, app, config.grants) == (beta, ["a", "z"])

        responses = []
        for backend in (None, mnemosyne_core):
            monkeypatch.setattr(provider, "mnemosyne_core", backend)
            result = search_evidence(world.config, request)
            fresh = evidence_freshness(world.config, {"app_project": app})
            recall = execute(world.config, "recall", request)
            for item in (result, fresh, recall):
                assert item["status"] == ("unauthorized" if reason else "ok")
                assert item.get("reason") == reason
            if reason:
                assert not result["results"] and not fresh["freshness"]["cacheable"]
                with pytest.raises(ProjectViewError, match=reason):
                    load_project_cloud("knowledge", provider_config=world.config, app_project=app)
            else:
                assert {r["citation"]["entity_id"] for r in result["results"]} == {"b-budget", "b-decision"}
                assert recall["knowledge"] == result["results"]
                cloud = load_project_cloud("knowledge", provider_config=world.config, app_project=app)
                assert set(cloud.ids) == {"entity:b-budget", "entity:b-decision"}
            responses.append((result["results"], result["message"], fresh["freshness"]["token"]))
        assert responses[0] == responses[1]


def test_revoked_collaborator_cannot_create_sidecar(tmp_path, monkeypatch):
    world = build_world(tmp_path)
    scope = world.scopes["alpha"]
    write_config(world.config, world.db, [
        grant("app", scope), grant("app", scope, "peer", "revoked", "reviewer"),
    ])
    request = dict(app_project="app", task_id="one", segment_id="draft", role="writer",
                   brief="private", event_type="note", share_with=["reviewer"])
    for backend in (None, mnemosyne_core):
        monkeypatch.setattr(provider, "mnemosyne_core", backend)
        result = execute(world.config, "record", request)
        assert (result["status"], result["reason"]) == ("unauthorized", "revoked")
        assert not world.db.with_name(world.db.name + ".experience.db").exists()


class TestRustCoreWiki:
    """Test wiki generation functions from Rust core."""

    def setup_method(self):
        """Create temporary directories for tests."""
        self.temp_dir = tempfile.mkdtemp()
        self.wiki_root = Path(self.temp_dir) / "wiki"
        self.wiki_root.mkdir(parents=True)

    def teardown_method(self):
        """Clean up temporary directories."""
        if os.path.exists(self.temp_dir):
            shutil.rmtree(self.temp_dir)

    def test_glob_markdown_empty(self):
        """Test glob_markdown with empty directory."""
        result = mnemosyne_core.glob_markdown(str(self.wiki_root), True)
        assert result == []

    def test_glob_markdown_with_files(self):
        """Test glob_markdown with markdown files."""
        # Create test files
        (self.wiki_root / "test1.md").write_text("# Test 1")
        (self.wiki_root / "test2.md").write_text("# Test 2")
        (self.wiki_root / "not_md.txt").write_text("Not markdown")

        subdir = self.wiki_root / "subdir"
        subdir.mkdir()
        (subdir / "nested.md").write_text("# Nested")

        # Test recursive
        result = mnemosyne_core.glob_markdown(str(self.wiki_root), True)
        assert len(result) == 3
        assert any(p.endswith("test1.md") for p in result)
        assert any(p.endswith("test2.md") for p in result)
        assert any(p.endswith("nested.md") for p in result)

        # Test non-recursive
        result = mnemosyne_core.glob_markdown(str(self.wiki_root), False)
        assert len(result) == 2

    def test_rebuild_index(self):
        """Test rebuild_index function."""
        entity_pages = [str(self.wiki_root / "entities" / "test.md")]
        source_pages = [str(self.wiki_root / "sources" / "test.md")]

        options = mnemosyne_core.IndexOptions(
            updated_at="2026-01-01T00:00:00+00:00",
            editor_guidance=["## Editing guidance", "- Add notes here"],
            include_log_link=True,
        )

        result = mnemosyne_core.rebuild_index(
            wiki_root=str(self.wiki_root),
            entity_pages=entity_pages,
            source_pages=source_pages,
            options=options,
        )

        assert "# Mnemosyne LLM Wiki Index" in result
        assert "## Entity pages" in result
        assert "## Source pages" in result
        assert "[[entities/test|Test]]" in result
        assert "[[sources/test|Test]]" in result
        assert "<!-- MNEMOSYNE:GENERATED:START -->" in result
        assert "<!-- MNEMOSYNE:GENERATED:END -->" in result

    def test_write_entity_page(self):
        """Test write_entity_page function."""
        entity = mnemosyne_core.EntityData(
            id="test-entity-123",
            label="test_function",
            entity_type="function",
            properties='{"language": "python", "lines": 42}',
            scope_id="global",
            source_channel="test",
        )

        relations = [
            mnemosyne_core.RelationData(
                source="test-entity-123",
                relation="calls",
                target="other-entity-456",
            )
        ]

        sources = [
            mnemosyne_core.SourceData(
                source_file="/path/to/file.py",
                source_id="file-py-123",
            )
        ]

        result_path = mnemosyne_core.write_entity_page(
            wiki_root=str(self.wiki_root),
            entity=entity,
            relations=relations,
            sources=sources,
        )

        # Verify file was created
        assert Path(result_path).exists()

        # Verify content
        content = Path(result_path).read_text(encoding="utf-8")
        assert "# test_function" in content
        assert "**Type**: `function`" in content
        assert "## Sources" in content
        assert "## Relations" in content
        assert "## Properties" in content
        assert "## Notes" in content

        # Verify frontmatter
        assert "page_type: entity" in content
        assert "entity_id: test-entity-123" in content

    def test_write_source_page(self):
        """Test write_source_page function."""
        source = mnemosyne_core.SourcePageData(
            source="notes/meeting.md",
            domain="daily",
            original_source="meeting.md",
            raw_path="/home/user/notes/meeting.md",
            content_hash="abc123def456",
            scope_id="daily-session-1",
            source_channel="cli",
        )

        entities = [
            mnemosyne_core.EntityData(
                id="person-1",
                label="Alice",
                entity_type="person",
                properties="{}",
                scope_id="daily-session-1",
                source_channel="cli",
            )
        ]

        result_path = mnemosyne_core.write_source_page(
            wiki_root=str(self.wiki_root),
            source=source,
            entities=entities,
            relations=[],
        )

        # Verify file was created
        assert Path(result_path).exists()

        # Verify content
        content = Path(result_path).read_text(encoding="utf-8")
        assert "# meeting" in content or "# meeting.md" in content
        assert "**Domain**: daily" in content
        assert "## Metadata" in content
        assert "## Extracted entities" in content

    def test_entity_page_manual_notes_preservation(self):
        """Test that manual notes are preserved when rewriting a page."""
        entity = mnemosyne_core.EntityData(
            id="test-123",
            label="test_entity",
            entity_type="test-type",
            properties="{}",
            scope_id="global",
            source_channel="test",
        )

        # Write initial page
        path1 = mnemosyne_core.write_entity_page(
            wiki_root=str(self.wiki_root),
            entity=entity,
            relations=[],
            sources=[],
        )

        assert Path(path1).parent.name == llm_wiki.LLMWikiMaintainer._slug("test-type")
        notes = "This is a manual note.\n\n## Follow-up\n유지해야 할 내용\n"
        with Path(path1).open("a", encoding="utf-8") as page:
            page.write(notes)

        # Rewrite page
        path2 = mnemosyne_core.write_entity_page(
            wiki_root=str(self.wiki_root),
            entity=entity,
            relations=[],
            sources=[],
        )

        assert Path(path2).read_text(encoding="utf-8").endswith(notes)

    def test_source_rewrite_preserves_notes_and_rejects_unmanaged_file(self):
        source = mnemosyne_core.SourcePageData("input.md", "daily", "input.md", "", "", "s", "cli")
        path = Path(mnemosyne_core.write_source_page(str(self.wiki_root), source, [], []))
        with path.open("a", encoding="utf-8") as page:
            page.write("Manual text\n")
        source.content_hash = "new-hash"
        mnemosyne_core.write_source_page(str(self.wiki_root), source, [], [])
        updated = path.read_text(encoding="utf-8")
        assert "new-hash" in updated and updated.endswith("Manual text\n")
        path.write_text("independent user document", encoding="utf-8")
        with pytest.raises(OSError):
            mnemosyne_core.write_source_page(str(self.wiki_root), source, [], [])
        assert path.read_text(encoding="utf-8") == "independent user document"


class TestRustCoreTypes:
    """Test Rust core type definitions."""

    def test_entity_data_creation(self):
        """Test creating EntityData."""
        entity = mnemosyne_core.EntityData(
            id="test-id",
            label="test-label",
            entity_type="test-type",
            properties="{}",
            scope_id="global",
            source_channel="test",
        )

        assert entity.id == "test-id"
        assert entity.label == "test-label"
        assert entity.entity_type == "test-type"

    def test_relation_data_creation(self):
        """Test creating RelationData."""
        relation = mnemosyne_core.RelationData(
            source="entity-1",
            relation="calls",
            target="entity-2",
        )

        assert relation.source == "entity-1"
        assert relation.relation == "calls"
        assert relation.target == "entity-2"


@pytest.mark.parametrize("populated", [False, True])
def test_index_matches_python_for_the_same_pages(tmp_path, monkeypatch, populated):
    wiki = llm_wiki.LLMWikiMaintainer(tmp_path)
    monkeypatch.setattr(wiki, "_now", lambda: "2026-01-01T00:00:00+00:00")
    if populated:
        for name, body in {
            "entities/project/z.md": "---\n# not a title\n---\n# 한글 제목\n",
            "entities/project/a-file.md": "no heading\n",
            "sources/daily/meeting.md": "# Meeting Notes\n",
            "sources/daily/legacy.md": "---\r# metadata\r---\r# 회의록\u2028본문",
            "sources/daily/nested/hidden.md": "# Not indexed\n",
            "log.md": "present",
        }.items():
            path = tmp_path / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_text(body, encoding="utf-8")
    # Exercise the actual binding and compare with an independently rendered Python index.
    entities = sorted((tmp_path / "entities").glob("*/*.md"))
    sources = sorted((tmp_path / "sources").glob("*/*.md"))
    native = mnemosyne_core.rebuild_index(
        str(tmp_path), list(map(str, entities)), list(map(str, sources)),
        mnemosyne_core.IndexOptions(wiki._now(), llm_wiki._EDITOR_GUIDANCE_LINES, populated),
    )
    monkeypatch.setattr(llm_wiki, "mnemosyne_core", None)
    expected = wiki._write_index().read_text(encoding="utf-8")
    assert native == expected
    monkeypatch.setattr(llm_wiki, "mnemosyne_core", mnemosyne_core)
    with (tmp_path / "index.md").open("a", encoding="utf-8") as page:
        page.write("\nManual footer\n")
    assert wiki._write_index().read_text(encoding="utf-8") == expected + "\nManual footer\n"


def test_bad_page_encoding_preserves_existing_index(tmp_path, monkeypatch):
    wiki = llm_wiki.LLMWikiMaintainer(tmp_path)
    index = wiki._write_index()
    original = index.read_bytes()
    page = tmp_path / "entities/project/broken.md"
    page.parent.mkdir(parents=True)
    page.write_bytes(b"\xff")
    for backend in (mnemosyne_core, None):
        monkeypatch.setattr(llm_wiki, "mnemosyne_core", backend)
        with pytest.raises(UnicodeDecodeError):
            wiki._write_index()
        assert index.read_bytes() == original
