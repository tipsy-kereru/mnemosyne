"""Local snapshots and model-free, versioned Markdown/text indexing."""

from __future__ import annotations

import hashlib
import json
import sqlite3
import stat
from collections.abc import Collection, Iterable
from contextlib import closing
from pathlib import Path

from mnemosyne.graph import lifecycle

_LIMIT = 50 * 1024 * 1024
_EXTRACTOR = "local-text-v1"
_ONTOLOGY = "document-v1"


def document_core():
    core = lifecycle._native
    return core if getattr(core, "GRAPH_DOCUMENT_FORMAT", None) == 1 else None


def _is_link(info) -> bool:
    return stat.S_ISLNK(info.st_mode) or bool(
        getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    )


def collect_files(
    root: Path, extensions: Collection[str], excluded: Iterable[Path] = (), *, code: bool = False
) -> list[Path]:
    """Discover supported regular files, preserving the caller's cache-key paths."""
    native = document_core()
    if native is not None and not code:
        return [Path(p) for p in native.document_files(root, list(extensions), list(excluded))]
    if getattr(native, "GRAPH_CODE_FORMAT", None) == 1:
        return [
            Path(p) for p in native.document_files(root, list(extensions), list(excluded), True)
        ]

    prefix = Path()
    for part in root.parts:
        prefix /= part
        if part not in (root.anchor, "..") and (part.startswith(".") or _is_link(prefix.lstat())):
            return []

    skip: set[Path] = set()
    if excluded:
        canonical = root.resolve(strict=True)
        for path in excluded:
            try:
                path = path.resolve(strict=True)
            except FileNotFoundError:
                continue
            if canonical.is_relative_to(path):
                return []
            if path.is_relative_to(canonical):
                skip.add(root / path.relative_to(canonical))

    files: list[Path] = []
    pending = [root]
    while pending:
        path = pending.pop()
        info = path.lstat()
        if _is_link(info):
            continue
        if stat.S_ISDIR(info.st_mode):
            pending.extend(
                child
                for child in path.iterdir()
                if not child.name.startswith(".")
                and child not in skip
                and not (code and child.name in {"node_modules", "target", "__pycache__", "venv"})
            )
        elif stat.S_ISREG(info.st_mode) and path.suffix.lower() in extensions:
            files.append(path)
    files.sort(key=lambda path: path.parts)
    return files


def snapshot(path: Path, max_bytes: int | None = None) -> tuple[str, bytes]:
    """Hash exactly the bytes read, including original line endings."""
    native = document_core()
    if native is not None:
        return native.document_snapshot(path, max_bytes)

    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or _is_link(info):
        raise OSError(f"not a regular file: {path}")
    if max_bytes is not None and info.st_size > max_bytes:
        raise OSError(f"{path} exceeds {max_bytes} bytes")
    with path.open("rb") as fh:
        data = fh.read() if max_bytes is None else fh.read(info.st_size + 1)
    if max_bytes is not None and len(data) != info.st_size:
        raise OSError(f"{path} changed while reading")
    return hashlib.sha256(data).hexdigest(), data


def _check_header(text, scope, channel):
    if text.partition("\n")[0].strip() != "---":
        return
    for line in text.split("\n")[1:]:
        if line.strip() == "---":
            break
        key, _, value = line.partition(":")
        key, value = key.strip().strip("'\""), value.strip().strip("'\"")
        if key == "scope_id" and value not in ("", "null", "~", scope):
            raise ValueError("document scope_id requires matching --scope-id")
        if key == "source_channel" and value and value != channel:
            raise ValueError("document source_channel requires matching --source-channel")


def _evidence(sid, file, text):
    from mnemosyne.extraction.longdoc.security import redact
    from mnemosyne.extraction.longdoc.tree_indexer import Section, split_markdown

    text = redact(text)
    sections = (
        [Section("root", text, 0, 0)] if file.suffix.lower() == ".txt" else split_markdown(text)
    )
    entities = [{"id": sid, "type": "document", "name": file.name}]
    relations = []
    occurrences = {}
    for section in sections:
        key = hashlib.sha256(section.title.encode()).hexdigest()
        occurrence = occurrences.get(key, 0)
        occurrences[key] = occurrence + 1
        for part, start in enumerate(range(0, max(1, len(section.body)), 1200)):
            if len(relations) == 5000:
                raise ValueError("document exceeds 5000 section parts")
            identity = f"{sid}:{key}:{occurrence}:{part}"
            entities.append(
                {
                    "id": identity,
                    "type": "section",
                    "name": section.title,
                    "properties": {
                        "ordinal": section.ordinal,
                        "level": section.level,
                        "part": part,
                    },
                    "locator": f"section:{section.ordinal}:{part}",
                    "excerpt": section.body[start : start + 1200],
                }
            )
            relations.append(
                {
                    "id": f"contains:{identity}",
                    "source_id": sid,
                    "target_id": identity,
                    "relation_type": "contains",
                }
            )
    return entities, relations


def _check_scope(conn, scope):
    if (
        scope is not None
        and not conn.execute(
            "SELECT 1 FROM scopes WHERE id=? AND source_channel IS NOT 'work-slack'", (scope,)
        ).fetchone()
    ):
        raise ValueError("missing or isolated document scope")


def _require_current(conn):
    names = {
        row[0]
        for row in conn.execute("SELECT name FROM sqlite_master WHERE type IN ('table','trigger')")
    }
    required = {
        "entity_history",
        "lifecycle_state",
        "lifecycle_sources",
        "lifecycle_versions",
        "lifecycle_evidence",
        "lifecycle_managed",
        "lifecycle_legacy",
        "lifecycle_approvals",
        "lifecycle_changes",
        "lifecycle_jobs",
        "lifecycle_reviews",
    }
    required.update(
        f"lifecycle_{role}_{table}_{op}"
        for role in ("guard", "dirty")
        for table in ("entities", "relations")
        for op in ("insert", "update", "delete")
    )
    if (
        not required <= names
        or not conn.execute(
            "SELECT 1 FROM lifecycle_state WHERE id=1 AND writing=0 AND generation>=0 AND wiki_dirty IN (0,1)"
        ).fetchone()
    ):
        raise ValueError("incomplete lifecycle schema or open writing gate")


def _index(
    conn,
    kg,
    path,
    scope,
    channel,
    excluded,
    dry_run,
    code,
    project_graph,
    changed_paths,
    git_changes,
    full_scan,
):
    native = document_core()
    scan = ()
    if changed_paths or git_changes or full_scan:
        if not project_graph:
            raise ValueError("file change options require --project-graph")
        if getattr(native, "GRAPH_PROJECT_CACHE_FORMAT", None) != 1:
            raise ValueError(
                "file change options require a GRAPH_PROJECT_CACHE_FORMAT=1 wheel or mnemosyne-native"
            )
        scan = (list(changed_paths), git_changes, full_scan)
    if project_graph:
        if not code:
            raise ValueError("--project-graph requires --code")
        if getattr(native, "GRAPH_PROJECT_CODE_FORMAT", None) != 1:
            raise ValueError(
                "project graph indexing requires a GRAPH_PROJECT_CODE_FORMAT=1 wheel or mnemosyne-native"
            )
        return json.loads(
            native.index_documents(
                conn, path, scope, channel, list(excluded), dry_run, True, True, *scan
            )
        )
    if code:
        if getattr(native, "GRAPH_CODE_FORMAT", None) != 1:
            raise ValueError(
                "code indexing requires a GRAPH_CODE_FORMAT=1 wheel or mnemosyne-native"
            )
        return json.loads(
            native.index_documents(conn, path, scope, channel, list(excluded), dry_run, True)
        )
    if native is not None:
        return json.loads(
            native.index_documents(conn, path, scope, channel, list(excluded), dry_run)
        )

    _require_current(conn)
    if not channel.strip() or channel.strip() == "work-slack":
        raise ValueError("invalid or isolated document channel")
    _check_scope(conn, scope)
    files = collect_files(path, {".md", ".markdown", ".txt"}, excluded)
    stats = dict(
        total=len(files), new_files=0, changed=0, unchanged=0, skipped=0, entities=0, relations=0
    )
    for file in files:
        location = str(file.resolve(strict=True))
        sid = "local-file:" + hashlib.sha256(location.encode()).hexdigest()
        prior = conn.execute("SELECT * FROM lifecycle_sources WHERE source_id=?", (sid,)).fetchone()
        digest, data = snapshot(file, _LIMIT)
        if prior:
            if (
                prior["kind"] != "local-document"
                or prior["scope_id"] != scope
                or prior["source_channel"] != channel
            ):
                raise ValueError("source identity scope/kind/channel cannot change")
            if prior["state"] != "applied" or prior["revision"] != prior["applied_revision"]:
                raise ValueError("document source is not applied")
            if (
                prior["content_hash"] == digest
                and prior["extractor_version"] == _EXTRACTOR
                and prior["ontology_version"] == _ONTOLOGY
            ):
                stats["unchanged"] += 1
                continue
        text = data.decode("utf-8-sig").replace("\r\n", "\n").replace("\r", "\n")
        if "\0" in text:
            raise ValueError(f"binary document: {location}")
        if "<!-- MNEMOSYNE:GENERATED:START -->" in text:
            stats["skipped"] += 1
            continue
        if file.suffix.lower() != ".txt":
            _check_header(text, scope, channel)
        entities, relations = _evidence(sid, file, text)
        stats["entities"] += len(entities)
        stats["relations"] += len(relations)
        stats["changed" if prior else "new_files"] += 1
        if dry_run:
            continue
        revision = prior["revision"] + 1 if prior else 1
        req = dict(
            action="replace",
            job_id=f"{sid}:{revision}",
            source_id=sid,
            revision=revision,
            source_version=digest,
            content_hash=digest,
            extractor_version=_EXTRACTOR,
            ontology_version=_ONTOLOGY,
            location=location,
            kind="local-document",
            scope_id=scope,
            source_channel=channel,
            checkpoint={"content_hash": digest},
            complete=True,
            entities=entities,
            relations=relations,
        )
        store = lifecycle.LifecycleStore(kg)
        with store._transaction():
            _check_scope(conn, scope)
            if snapshot(file, _LIMIT)[0] != digest or str(file.resolve(strict=True)) != location:
                raise ValueError("document changed while indexing")
            if store._observe(req)["status"] != "observed":
                raise ValueError("concurrent document observation")
            result = store._replace(req)
            result.update(store.status())
            conn.execute(
                "INSERT INTO lifecycle_jobs VALUES (?,?,?,?)",
                (req["job_id"], lifecycle._digest(req), lifecycle._json(result), lifecycle._now()),
            )
    return stats


def index_documents(
    kg,
    path: Path,
    *,
    scope_id=None,
    source_channel="cli",
    exclude_paths=(),
    dry_run=False,
    code=False,
    project_graph=False,
    changed_paths=(),
    git_changes=False,
    full_scan=False,
):
    """Commit per file, or atomically for a registered code project with project_graph=True."""
    with kg._writer_lock:
        return _index(
            kg.conn,
            kg,
            path,
            scope_id,
            source_channel,
            exclude_paths,
            dry_run,
            code,
            project_graph,
            changed_paths,
            git_changes,
            full_scan,
        )


def watch_project(
    db: Path,
    path: Path,
    *,
    emit,
    scope_id=None,
    source_channel="cli",
    exclude_paths=(),
    debounce_ms=25,
    reconcile_secs=300,
):
    """Stream committed project updates as JSON lines until interrupted."""
    core = document_core()
    if getattr(core, "GRAPH_PROJECT_WATCH_FORMAT", None) != 1:
        raise ValueError("watch requires a GRAPH_PROJECT_WATCH_FORMAT=1 wheel or mnemosyne-native")
    db = db.resolve(strict=True)
    with closing(sqlite3.connect(db.as_uri() + "?mode=rw", uri=True, timeout=30)) as conn:
        _cache = core.install_sqlite_driver(conn)
        core.watch_project(
            conn,
            path,
            db,
            scope_id,
            source_channel,
            list(exclude_paths),
            debounce_ms,
            reconcile_secs,
            emit,
        )


def index_path(
    db: Path,
    path: Path,
    *,
    scope_id=None,
    source_channel="cli",
    exclude_paths=(),
    dry_run=False,
    code=False,
    project_graph=False,
    changed_paths=(),
    git_changes=False,
    full_scan=False,
):
    """CLI entry: never create or migrate a graph as an indexing side effect."""
    from mnemosyne.graph import KnowledgeGraph

    core = document_core()
    mode = "ro" if dry_run or not core else "rw"
    with closing(
        sqlite3.connect(db.resolve(strict=True).as_uri() + f"?mode={mode}", uri=True, timeout=30)
    ) as conn:
        conn.row_factory = sqlite3.Row
        if core:
            _cache = core.install_sqlite_driver(conn)
        if core or dry_run or code or project_graph or changed_paths or git_changes or full_scan:
            return _index(
                conn,
                None,
                path,
                scope_id,
                source_channel,
                exclude_paths,
                dry_run,
                code,
                project_graph,
                changed_paths,
                git_changes,
                full_scan,
            )
        _require_current(conn)
    with closing(KnowledgeGraph(str(db))) as kg:
        return index_documents(
            kg, path, scope_id=scope_id, source_channel=source_channel, exclude_paths=exclude_paths
        )
