"""Compare native launch vs resident indexing: python scripts/bench/native_project_watch.py NATIVE_EXE."""

import json
import os
import platform
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from collections import Counter
from contextlib import closing
from pathlib import Path
from queue import Empty
from statistics import median
from time import perf_counter_ns

from native_project_incremental import BODY, FANOUT, ORIGINAL, REPEATS, corpus, snapshot

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.smoke_native import watch  # noqa: E402

DEBOUNCE_MS = 25
TIMEOUT = 30


def sequence():
    yield "initial", ()
    source = ORIGINAL
    for _ in range(REPEATS):
        yield "unchanged", (source,)
        source = BODY if source == ORIGINAL else ORIGINAL
        yield "body_edit", (source,)
        yield "rename", (source.replace(b"scale", b"shift"),)
        yield "restore", (source,)
    other = ORIGINAL if source == BODY else BODY
    yield "burst", (other, source, other, source, other)


def receive(messages, deadline, *, idle=False):
    remaining = (deadline - perf_counter_ns()) / 1e9
    if remaining <= 0:
        raise TimeoutError("watch did not settle")
    quiet = 3 * DEBOUNCE_MS / 1000
    try:
        end, line = messages.get(timeout=min(remaining, quiet) if idle else remaining)
    except Empty:
        if idle and remaining >= quiet:
            return None
        raise TimeoutError("watch did not reply") from None
    if not line:
        raise RuntimeError("watch stdout closed unexpectedly")
    reply = json.loads(line)
    if reply["event"] == "error":
        raise RuntimeError(reply)
    if reply["event"] != "ready":
        assert (reply["event"], reply["mode"], reply["reason"]) == ("indexed", "paths", "change"), (
            reply
        )
    return end, reply


def noop(reply):
    stats = reply["stats"]
    return reply["event"] == "indexed" and not any(
        stats[key] for key in ("new_files", "changed", "removed", "parsed_files", "skipped")
    )


def benchmark(exe, root, pairs):
    folder = root / "corpus"
    files, _, size = corpus(folder, pairs)
    provider = folder / "provider.py"
    env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), MNEMOSYNE_HOME=str(root))
    cli_db, watch_db = root / "cli.db", root / "watch.db"

    def invoke(*args):
        return subprocess.check_output(
            [exe, *args, "--db-path", cli_db], cwd=root, env=env, timeout=TIMEOUT
        )

    invoke("graph", "init")
    scope = json.loads(invoke("project", "register", folder, "--name", "Bench"))["scope_id"]
    shutil.copyfile(cli_db, watch_db)
    results, graphs, reference = {}, {}, []

    def record(mode, step, case, stats, elapsed, before):
        initial = case == "initial"
        renamed = case == "rename"
        changed = int(case not in ("initial", "unchanged"))
        assert stats["total"] == len(files) and stats["changed"] == changed, stats
        assert stats["new_files"] == (len(files) if initial else 0), stats
        assert stats["parsed_files"] == (len(files) if initial else changed), stats
        assert stats["removed"] == stats["skipped"] == 0, stats
        if mode == "watch":
            assert stats["hashed_files"] == (len(files) if initial else 1), stats

        db = cli_db if mode == "cli" else watch_db
        graph, sql = snapshot(db, scope, before)
        assert sql["revision"] == (1 if initial else before["revision"] + changed), sql
        assert sql["cross_file_calls"] == len(files) - 3 - FANOUT * renamed, sql
        # Body-only edits preserve the graph. Check the indexed source hash separately.
        with closing(sqlite3.connect(db)) as conn:
            ((digest, stamp),) = conn.execute(
                "SELECT content_hash,stamp FROM lifecycle_project_files WHERE path='provider.py'"
            )
            # snapshot checks all active keys and payloads but normalizes provenance revisions.
            # Only the small set no longer at revision 1 needs an explicit revision comparison.
            revised = set(
                conn.execute(
                    "SELECT source_id,revision,kind,target_id FROM lifecycle_evidence "
                    "WHERE active=1 AND revision<>1"
                )
            )
        if not initial:
            assert (digest != before["digest"]) == bool(changed), case
            if stamp is not None:
                assert stamp != before["stamp"], (mode, case, "save not observed")
        if mode == "cli":
            graphs.setdefault(renamed, graph)
            reference.append((sql, digest, revised))
        assert graph == graphs[renamed], (mode, step, case, "graph or active evidence differs")
        assert (sql, digest, revised) == reference[step], (mode, step, case, sql, reference[step])
        row = results.setdefault(case, {}).setdefault(mode, {"samples_ms": [], "hashed_files": []})
        row["samples_ms"].append(elapsed / 1e6)
        row["hashed_files"].append(stats["hashed_files"])
        return dict(sql, digest=digest, stamp=stamp)

    before = Counter()
    for step, (case, saves) in enumerate(sequence()):
        start = perf_counter_ns()
        for source in saves:
            provider.write_bytes(source)
        raw = invoke("ingest", "index", folder, "--code", "--project-graph")
        elapsed = perf_counter_ns() - start
        before = record("cli", step, case, json.loads(raw), elapsed, before)

    provider.write_bytes(ORIGINAL)
    before = Counter()
    with watch([exe, "ingest", "watch", folder, "--db-path", watch_db], root, env) as (
        messages,
        start,
    ):
        for step, (case, saves) in enumerate(sequence()):
            if saves:
                start = perf_counter_ns()
                for source in saves:
                    provider.write_bytes(source)
            deadline = start + TIMEOUT * 10**9
            duplicates = 0
            while True:
                end, reply = receive(messages, deadline)
                if case == "initial":
                    assert (reply["event"], reply["mode"], reply["reason"]) == (
                        "ready",
                        "full",
                        "startup",
                    ), reply
                    break
                assert reply["event"] == "indexed", reply
                if not noop(reply) or (case == "unchanged" and end >= start):
                    assert end >= start, reply
                    break
                duplicates += 1
            before = record("watch", step, case, reply["stats"], end - start, before)
            # Require a quiet window immediately before the next save, especially same-byte writes.
            while extra := receive(messages, deadline, idle=True):
                assert noop(extra[1]), extra
                duplicates += 1
            row = results[case]["watch"]
            row.setdefault("index_ms", []).append(reply["index_ms"])
            row.setdefault("duplicate_noops", []).append(duplicates)

    for result in results.values():
        for row in result.values():
            row["median_ms"] = median(row["samples_ms"])
        result["watch"]["median_index_ms"] = median(result["watch"]["index_ms"])
        result["watch_over_cli"] = result["watch"]["median_ms"] / result["cli"]["median_ms"]
    return dict(
        files=len(files), bytes=size, direct_users=FANOUT, indirect_users=FANOUT, results=results
    )


if __name__ == "__main__":
    if len(sys.argv) != 2 or not __debug__:
        raise SystemExit(
            "Usage: python scripts/bench/native_project_watch.py NATIVE_EXE (assertions required)"
        )
    native = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as temp:
        projects = [
            benchmark(native, Path(temp).resolve() / str(pairs), pairs) for pairs in (56, 499)
        ]
    print(
        json.dumps(
            dict(
                platform=platform.platform(),
                sqlite=sqlite3.sqlite_version,
                executable_bytes=native.stat().st_size,
                repeats=REPEATS,
                default_debounce_ms=DEBOUNCE_MS,
                method="Same registered seed and root; CLI sequence first, restore source, then resident watch. "
                "Initial once from launch to exit/ready. Each round saves identical bytes, toggles x*2/x*7, "
                "renames scale to shift, then restores scale. Burst once: five rapid body toggles, one CLI "
                "invocation or one changing watch batch plus reported duplicate no-ops. Wall ms include writes "
                "through CLI exit or watch reply including debounce; exclude SQL and idle checks. index_ms is "
                "watch internal time. Compared source hash, current graph, active evidence and revision counts "
                "at each step. watch_over_cli is the ratio of medians.",
                projects=projects,
            ),
            indent=2,
        )
    )
