"""Incremental update for mnemosyne update command."""

from __future__ import annotations

import logging
import sqlite3
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Optional

from mnemosyne.ingest.documents import collect_files, snapshot
from mnemosyne.ingest.ingester import Ingester, IngestResult, is_generated_wiki, result_to_dict
from mnemosyne.ingest.llm_extractor import SUPPORTED_EXTENSIONS

logger = logging.getLogger(__name__)


@dataclass
class UpdateStats:
    """Aggregated stats for an incremental update run."""

    total: int = 0
    changed: int = 0
    new_files: int = 0
    unchanged: int = 0
    errors: int = 0
    pruned: int = 0
    results: list[IngestResult] = field(default_factory=list)


# @MX:ANCHOR: [AUTO] Updater is the public incremental-update entry point.
# @MX:REASON: Called by CLI and library users; fan_in >= 3 in pipeline orchestration.
class Updater:
    """Re-extract changed files since the last successful ingestion."""

    def __init__(
        self,
        db_path: Optional[Path] = None,
        raw_root: Optional[Path] = None,
        wiki_root: Optional[Path] = None,
        include_wiki_excerpts: bool = False,
        dry_run: bool = False,
        exclude_paths: Optional[list[Path]] = None,
    ) -> None:
        self.db_path = db_path
        self.raw_root = raw_root or (Path.home() / "mnemosyne" / "raw")
        self.wiki_root = wiki_root
        self.include_wiki_excerpts = include_wiki_excerpts
        self.dry_run = dry_run
        self.exclude_paths = tuple(path.expanduser() for path in (exclude_paths or []))
        if wiki_root is not None:
            self.exclude_paths += (wiki_root,)

    def update(
        self,
        path: Optional[Path] = None,
        domain: Optional[str] = None,
        scope_id: Optional[str] = None,
        source_channel: str = "cli",
        prune: bool = False,
    ) -> UpdateStats:
        """Walk ``path`` (default: ``raw_root``) and re-extract changed files."""
        return self._scan(path, domain, scope_id, source_channel, prune, stats_only=False)

    def stats_only(self, path: Optional[Path] = None) -> UpdateStats:
        """Compute change stats without performing extraction."""
        return self._scan(path, stats_only=True)

    def _scan(
        self,
        path: Optional[Path],
        domain: Optional[str] = None,
        scope_id: Optional[str] = None,
        source_channel: str = "cli",
        prune: bool = False,
        *,
        stats_only: bool,
    ) -> UpdateStats:
        scan_root = path.expanduser() if path else self.raw_root
        if not scan_root.exists():
            scan_root.mkdir(parents=True, exist_ok=True)

        ingester = Ingester(
            db_path=self.db_path,
            raw_root=self.raw_root,
            wiki_root=self.wiki_root,
            include_wiki_excerpts=self.include_wiki_excerpts,
            dry_run=self.dry_run or stats_only,
        )
        stats = UpdateStats()
        try:
            kg = ingester._get_kg()  # noqa: SLF001 -- intentional internal access
            cache = self._load_cache(kg.conn)
            for file_path in collect_files(scan_root, SUPPORTED_EXTENSIONS, self.exclude_paths):
                source = str(file_path)
                cached = cache.get(source)
                try:
                    file_snapshot = snapshot(file_path)
                    if is_generated_wiki(file_path, file_snapshot[1]):
                        continue
                    if cached == file_snapshot[0]:
                        stats.unchanged += 1
                        continue
                    if not stats_only:
                        result = ingester._add_file(  # noqa: SLF001
                            file_path,
                            domain=domain or self._infer_domain(file_path),
                            scope_id=scope_id,
                            source_channel=source_channel,
                            file_snapshot=file_snapshot,
                        )
                        stats.results.append(result)
                        if result.errors:
                            stats.errors += 1
                            continue
                except (OSError, sqlite3.Error, ValueError) as exc:
                    stats.errors += 1
                    stats.results.append(IngestResult(source=source, errors=[str(exc)]))
                    logger.error("Update failed for %s: %s", file_path, exc)
                    continue

                if cached is None:
                    stats.new_files += 1
                else:
                    stats.changed += 1

            stats.total = stats.new_files + stats.changed + stats.unchanged + stats.errors
            if prune:
                stats.pruned = self._prune(kg.conn, cache)
        finally:
            ingester.close()
        return stats

    @staticmethod
    def _infer_domain(path: Path) -> str:
        # Path layout: raw/<domain>/...
        parts = [p.lower() for p in path.parts]
        for known in ("coding", "daily", "legal"):
            if known in parts:
                return known
        return "daily"

    @staticmethod
    def _load_cache(conn: sqlite3.Connection) -> dict[str, str]:
        rows = conn.execute(
            "SELECT file_path, content_hash FROM ingest_cache"
        ).fetchall()
        return {row["file_path"]: row["content_hash"] for row in rows}

    @staticmethod
    def _prune(conn: sqlite3.Connection, cache: dict[str, str]) -> int:
        # @MX:NOTE: [AUTO] Prune only removes cache entries; entity removal is v2.
        removed = 0
        for file_path in list(cache.keys()):
            if not Path(file_path).exists():
                conn.execute(
                    "DELETE FROM ingest_cache WHERE file_path = ?", (file_path,)
                )
                removed += 1
        if removed:
            conn.commit()
        return removed


def stats_to_dict(stats: UpdateStats) -> dict[str, Any]:
    """Serialize :class:`UpdateStats` to a JSON-friendly dict."""
    return {
        "total": stats.total,
        "changed": stats.changed,
        "new_files": stats.new_files,
        "unchanged": stats.unchanged,
        "errors": stats.errors,
        "pruned": stats.pruned,
        "results": [result_to_dict(r) for r in stats.results],
    }
