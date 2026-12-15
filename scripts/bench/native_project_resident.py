"""Compare resident native watchers: native_project_resident.py PREVIOUS_EXE NEW_EXE."""

import json
import os
import platform
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import zlib
from collections import Counter
from contextlib import closing, contextmanager
from hashlib import sha256
from pathlib import Path
from statistics import median
from time import perf_counter_ns

from native_project_incremental import BODY, FANOUT, ORIGINAL, RENAMED, corpus, snapshot
from native_project_watch import TIMEOUT, noop, receive

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.smoke_native import watch  # noqa: E402

if os.name == "nt":
    import ctypes
    from ctypes import wintypes

    from native_project_cache import MemoryCounters, memory_info

    # IO_COUNTERS contains three operation counts followed by three transfer counts.
    IoCounters = ctypes.c_uint64 * 6
    get_io = ctypes.WinDLL("kernel32", use_last_error=True).GetProcessIoCounters
    get_io.argtypes = [wintypes.HANDLE, ctypes.POINTER(IoCounters)]
    get_io.restype = wintypes.BOOL

    def written_bytes(handle):
        counters = IoCounters()
        if not get_io(handle, ctypes.byref(counters)):
            raise ctypes.WinError(ctypes.get_last_error())
        return counters[4]


DEBOUNCE_MS = 5
REPEATS = 5
V2 = "tree-sitter-project-v2"
V3 = "tree-sitter-project-v3"
V4 = "tree-sitter-project-v4"
CHUNK = 32
IDENTITY = "source_id,scope_id,kind,source_channel,location,ontology_version"


def rss_bytes(proc):
    if os.name == "nt":
        counters = MemoryCounters(ctypes.sizeof(MemoryCounters))
        if not memory_info(proc._handle, ctypes.byref(counters), counters.cb):
            raise ctypes.WinError(ctypes.get_last_error())
        # WorkingSetSize immediately follows PeakWorkingSetSize in PROCESS_MEMORY_COUNTERS.
        return counters.remaining[0]
    if sys.platform.startswith("linux"):
        pages = int(Path(f"/proc/{proc.pid}/statm").read_text().split()[1])
        return pages * os.sysconf("SC_PAGE_SIZE")
    return 1024 * int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(proc.pid)]))


def save(messages, path, data, unchanged):
    start = perf_counter_ns()
    path.write_bytes(data)
    deadline = start + TIMEOUT * 10**9
    while True:
        end, reply = receive(messages, deadline)
        assert reply["event"] == "indexed", reply
        # A late duplicate notification must not stand in for a content change.
        if not noop(reply) or (unchanged and end >= start):
            assert end >= start, reply
            return reply, (end - start) / 1e6


def verify(stats, total, case, impact, changed):
    assert stats["total"] == total and stats["hashed_files"] == 1, stats
    assert stats["changed"] == stats["parsed_files"] == stats["cache_writes"] == changed, stats
    assert stats["unchanged"] == total - changed, stats
    assert stats["new_files"] == stats["removed"] == stats["skipped"] == 0, stats
    assert stats["affected"] == sorted(impact), (case, stats)
    assert stats["dependencies"] == total - 3, stats
    assert stats["cross_file_calls"] == total - 3 - FANOUT * (case == "rename"), stats


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


def manifest_hash(version, hashes, module):
    # Rows arrive in path order. Rebuild the entire tree independently of watcher edits.
    if version != V4:
        return sha256(compact({"hashes": hashes, "go_module": module})).hexdigest()
    pairs = list(hashes.items())
    level = [
        sha256(b"\x00" + b"".join(map(compact, pairs[i : i + CHUNK]))).digest()
        for i in range(0, len(pairs), CHUNK)
    ]
    width = 1 << (len(level) - 1).bit_length() if level else 1
    level.extend([bytes(32)] * (width - len(level)))
    while len(level) > 1:
        level = [
            sha256(b"\x01" + level[i] + level[i + 1]).digest() for i in range(0, len(level), 2)
        ]
    return sha256(b"\x02" + len(hashes).to_bytes(8, "big") + level[0] + compact(module)).hexdigest()


@contextmanager
def pinned_wal(db, io):
    # Pin frame zero on the closed seed, before even the first startup write. A
    # checkpoint cannot recycle the WAL while this reader still needs the old DB.
    wal = Path(f"{db}-wal")
    with closing(sqlite3.connect(db)) as reader:
        assert reader.execute("PRAGMA journal_mode").fetchone() == ("wal",)
        assert reader.execute("PRAGMA encoding").fetchone() == ("UTF-8",)
        reader.execute("BEGIN")
        assert reader.execute("SELECT revision FROM lifecycle_sources").fetchone() == (1,)
        assert wal.stat().st_size == 0
        io["page_bytes"] = reader.execute("PRAGMA page_size").fetchone()[0]
        yield wal
        reader.rollback()
        io["wal_bytes"] = wal.stat().st_size
        if os.name == "nt":
            before = written_bytes(-1)  # GetCurrentProcess pseudo-handle
        assert reader.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone() == (0, 0, 0)
        if os.name == "nt":
            io["checkpoint_write_bytes"] = written_bytes(-1) - before


def observation(conn, reply, wall, rss, wal_added):
    ((version, size),) = conn.execute(
        "SELECT extractor_version,length(CAST(checkpoint AS BLOB)) FROM lifecycle_sources"
    )
    assert version in (V2, V3, V4) and size > 0, (version, size)
    assert wal_added >= 0 and rss > 0, (wal_added, rss)
    stats = reply["stats"]
    reported = "manifest_hashed_files" in stats
    assert reported == ("fact_writes" in stats) and (reported or version != V4), stats
    # Legacy watchers hash the full manifest on load/commit and serialize every cache write.
    startup = reply["event"] == "ready"
    if reported:
        hashed, writes = stats["manifest_hashed_files"], stats["fact_writes"]
    else:
        hashed = stats["total"] if startup or stats["changed"] else 0
        writes = stats["cache_writes"]
    if not stats["changed"]:
        assert writes == 0 and (hashed == 0 or (startup and hashed == stats["total"])), stats
    return dict(
        index_ms=reply["index_ms"],
        wall_ms=wall,
        rss_bytes=rss,
        cache_reads=stats["cache_reads"],
        work_counters="reported" if reported else "inferred",
        manifest_hashed_files=hashed,
        fact_writes=writes,
        extractor_version=version,
        checkpoint_bytes=size,
        wal_bytes_added=wal_added,
    )


def checkpoint_state(conn, version, stats, identity, revision, expected):
    (source,) = conn.execute(
        f"SELECT {IDENTITY},revision,applied_revision,state,content_hash,source_version,checkpoint "
        "FROM lifecycle_sources"
    )
    assert source[:-3] == (*identity, revision, revision, "applied"), source[:-3]
    content_hash, source_version, raw = source[-3:]
    checkpoint = json.loads(raw)
    hashes, digests, edges = {}, {}, []
    dependencies = "NULL" if version == V2 else "dependencies"
    for path, digest, facts, file_hash, stamp, providers in conn.execute(
        f"SELECT path,digest,facts,content_hash,stamp,{dependencies} FROM lifecycle_project_files "
        "WHERE source_id=? ORDER BY path",
        (identity[0],),
    ):
        length, expected_hash = expected[path]
        if not facts:
            ((facts,),) = conn.execute(
                "SELECT facts FROM lifecycle_project_facts WHERE source_id=? AND path=?",
                (identity[0], path),
            )
        raw = zlib.decompress(facts) if isinstance(facts, bytes) else facts.encode()
        assert file_hash == expected_hash and sha256(raw).hexdigest() == digest, path
        if stamp is not None:
            assert int(stamp.split(":", 4)[3]) == length, (path, stamp, length)
        hashes[path] = file_hash
        digests[path] = digest
        if providers is not None:
            targets = json.loads(providers)
            assert targets and targets == sorted(set(targets)), (path, targets)
            edges.extend([path, target] for target in targets)
    assert len(hashes) == len(expected) == stats["total"]
    if version == V2:
        assert checkpoint["manifest"]["hashes"] == hashes
        module = checkpoint["manifest"]["go_module"]
        edges = checkpoint["edges"]
    else:
        assert set(checkpoint) == {"go_module", "cross_file_calls", "graph_digest"}
        module = checkpoint["go_module"]
        # Paths and each non-empty provider list are already sorted.
        graph = compact([edges, checkpoint["cross_file_calls"]])
        assert sha256(graph).hexdigest() == checkpoint["graph_digest"]
    assert module is None  # Python-only corpus
    assert manifest_hash(version, hashes, module) == content_hash == source_version, version
    assert len(edges) == stats["dependencies"]
    assert checkpoint["cross_file_calls"] == stats["cross_file_calls"]
    return content_hash, (edges, checkpoint["cross_file_calls"], digests)


def summarize(result, metrics):
    ratios = result["new_over_previous"] = {}
    for metric in metrics:
        key = "median_" + metric
        for mode in ("previous", "new"):
            result[mode][key] = median(result[mode][metric])
        if result["previous"][key]:
            ratios[metric] = result["new"][key] / result["previous"][key]


def benchmark(engines, root, pairs):
    folder = root / "corpus"
    files, affected, size = corpus(folder, pairs)
    total = len(files)
    expected, chunk_sizes = {}, {}
    for i, name in enumerate(sorted(files)):
        data = (folder / name).read_bytes()
        expected[name] = len(data), sha256(data).hexdigest()
        chunk_sizes[name] = min(CHUNK, total - i // CHUNK * CHUNK)
    provider = folder / "provider.py"
    worker = folder / "worker0.py"
    original_worker = worker.read_bytes()
    branch = {worker.name, "view0.py"}
    steps = (
        ("unchanged", provider, ORIGINAL, set()),
        ("body_edit", provider, BODY, affected),
        ("rename", provider, RENAMED, affected),
        ("restore", provider, BODY, affected),
        ("rewire", worker, original_worker.replace(b"from provider", b"from other"), branch),
        ("old_provider_edit", provider, ORIGINAL, affected - branch),
        ("rewire_back", worker, original_worker, branch),
    )
    env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), MNEMOSYNE_HOME=str(root))
    seed = root / "seed.db"

    def setup(*args):
        return subprocess.check_output(
            [engines["previous"], *args, "--db-path", seed], cwd=root, env=env, timeout=TIMEOUT
        )

    setup("graph", "init")
    scope = json.loads(setup("project", "register", folder, "--name", "Bench"))["scope_id"]
    setup("ingest", "index", folder, "--code", "--project-graph")
    with closing(sqlite3.connect(seed)) as conn:
        (source,) = conn.execute(f"SELECT extractor_version,{IDENTITY} FROM lifecycle_sources")
    seed_version, identity = source[0], source[1:]
    assert seed_version in (V2, V3, V4) and identity[1] == scope, source
    results, memory, reference, graphs = {}, {}, {}, {}
    initialization, db_bytes, io = {}, {}, {}
    for mode, exe in engines.items():
        db = root / f"{mode}.db"
        shutil.copyfile(seed, db)
        command = [
            exe,
            "ingest",
            "watch",
            folder,
            "--db-path",
            db,
            "--debounce-ms",
            str(DEBOUNCE_MS),
        ]
        # Both watchers start with the same two refreshed stamps relative to the seed.
        provider.write_bytes(ORIGINAL)
        worker.write_bytes(original_worker)
        io[mode] = {}
        with (
            pinned_wal(db, io[mode]) as wal,
            watch(command, root, env, include_process=True) as (messages, start, proc),
        ):
            end, ready = receive(messages, start + TIMEOUT * 10**9)
            assert (ready["event"], ready["mode"], ready["reason"]) == (
                "ready",
                "full",
                "startup",
            ), ready
            stats = ready["stats"]
            assert stats["total"] == stats["unchanged"] == stats["hashed_files"] == total, stats
            assert not stats["parsed_files"] and not stats["affected"], stats
            revision = 1
            with closing(sqlite3.connect(db)) as conn:

                def validate(trial, case, sample, stats):
                    digest, checkpoint = checkpoint_state(
                        conn, sample["extractor_version"], stats, identity, revision, expected
                    )
                    graph, sql = snapshot(db, scope, Counter())
                    assert sql["cross_file_calls"] == stats["cross_file_calls"], sql
                    assert sql["relations"]["depends_on"] == total - 3, sql
                    # Body edits leave facts and the projected graph unchanged. Retain only
                    # three normalized snapshots, but compare exact evidence revisions per step.
                    topology = (case == "rename", case in ("rewire", "old_provider_edit"))
                    state = graph, checkpoint
                    assert state == graphs.setdefault(topology, state), (mode, trial, case)
                    revised = set(
                        conn.execute(
                            "SELECT source_id,revision,kind,target_id,payload FROM lifecycle_evidence "
                            "WHERE active=1 AND revision<>1"
                        )
                    )
                    key = trial, case
                    if mode == "previous":
                        reference[key] = sql, revised
                    else:
                        assert (sql, revised) == reference.pop(key), (
                            key,
                            "SQL or evidence differs",
                        )
                    return digest

                startup = observation(
                    conn, ready, (end - start) / 1e6, rss_bytes(proc), wal.stat().st_size
                )
                assert startup["extractor_version"] == seed_version, startup
                before = validate(0, "startup", startup, stats)
                initialization[mode] = {"startup": startup}
                for trial in range(REPEATS + 1):
                    # Each round starts with a same-byte save. Drain prior duplicates first.
                    deadline = perf_counter_ns() + TIMEOUT * 10**9
                    while extra := receive(messages, deadline, idle=True):
                        assert noop(extra[1]), extra
                    for case, path, data, impact in steps:
                        changed = int(case != "unchanged")
                        start_bytes = wal.stat().st_size
                        if os.name == "nt":
                            start_io = written_bytes(proc._handle)
                        reply, wall = save(messages, path, data, not changed)
                        if os.name == "nt":
                            transferred = written_bytes(proc._handle) - start_io
                        rss = rss_bytes(proc)
                        sample = observation(
                            conn, reply, wall, rss, wal.stat().st_size - start_bytes
                        )
                        added = sample["wal_bytes_added"]
                        if changed:
                            assert added > 0, (mode, trial, case)
                        header = 32 if not start_bytes and added else 0
                        frames, remainder = divmod(added - header, io[mode]["page_bytes"] + 24)
                        assert not remainder, (mode, case, added)
                        sample["wal_frames"] = frames
                        if os.name == "nt":
                            sample["watcher_write_bytes"] = transferred
                        stats = reply["stats"]
                        verify(stats, total, case, impact, changed)
                        revision += changed
                        expected[path.name] = len(data), sha256(data).hexdigest()
                        digest = validate(trial, case, sample, stats)
                        assert (digest != before) == bool(changed), (mode, case)
                        before = digest
                        version = sample["extractor_version"]
                        if revision == 1:
                            assert version == seed_version, sample
                        elif revision == 2:
                            initialization[mode]["first_edit"] = sample
                        else:
                            first = initialization[mode]["first_edit"]
                            assert version == first["extractor_version"], sample
                        if changed and sample["work_counters"] == "reported":
                            assert version == V4, sample
                            conversion = revision == 2 and seed_version != V4
                            hashed = total if conversion else chunk_sizes[path.name]
                            assert sample["manifest_hashed_files"] == hashed, (case, sample)
                            if revision == 2 and seed_version == V2:
                                assert sample["fact_writes"] in (0, 1), sample
                            else:
                                writes = int(case in ("rename", "restore", "rewire", "rewire_back"))
                                assert sample["fact_writes"] == writes, (case, sample)
                        if trial == 0:
                            if case == "rename":
                                initialization[mode]["first_projection"] = sample
                            continue
                        row = results.setdefault(case, {}).setdefault(
                            mode, {"affected": stats["affected"]}
                        )
                        if mode == "new":
                            assert stats["graph_cache_hit"] is True, stats
                            assert stats["cache_reads"] == 0 and stats["cache_hits"] >= changed, (
                                stats
                            )
                            sample.update(
                                graph_cache_hit=stats["graph_cache_hit"],
                                cache_hits=stats["cache_hits"],
                            )
                        for name, value in sample.items():
                            row.setdefault(name, []).append(value)
                    if trial == 0:
                        memory[mode] = dict(after_warmup_bytes=rss)
                memory[mode]["after_edits_bytes"] = rss
        db_bytes[mode] = db.stat().st_size

    cycle_metrics = (
        "index_ms",
        "wall_ms",
        "wal_bytes_added",
        "wal_frames",
        "manifest_hashed_files",
        "fact_writes",
    )
    if os.name == "nt":
        cycle_metrics += ("watcher_write_bytes",)
    warm_cycles = {}
    for mode in engines:
        warm_cycles[mode] = {
            metric: [
                sum(cycle)
                for cycle in zip(*(row[mode][metric] for row in results.values()), strict=True)
            ]
            for metric in cycle_metrics
        }
    summarize(warm_cycles, cycle_metrics)
    if seed_version != V4 and initialization["new"]["first_edit"]["extractor_version"] == V4:
        old, new = warm_cycles["previous"], warm_cycles["new"]
        assert new["median_fact_writes"] < old["median_fact_writes"]
        if total > CHUNK:
            assert new["median_manifest_hashed_files"] < old["median_manifest_hashed_files"]
    for result in results.values():
        summarize(result, (*cycle_metrics, "rss_bytes", "cache_reads", "checkpoint_bytes"))
    return dict(
        files=total,
        bytes=size,
        direct_users=FANOUT,
        seed_bytes=seed.stat().st_size,
        seed_version=seed_version,
        initialization=initialization,
        warm_cycles=warm_cycles,
        db_bytes=db_bytes,
        io=io,
        memory=memory,
        results=results,
    )


if __name__ == "__main__":
    if len(sys.argv) != 3 or not __debug__:
        raise SystemExit(
            "Usage: python scripts/bench/native_project_resident.py PREVIOUS_EXE NEW_EXE (assertions required)"
        )
    engines = {"previous": Path(sys.argv[1]).resolve(), "new": Path(sys.argv[2]).resolve()}
    with tempfile.TemporaryDirectory() as temp:
        projects = [
            benchmark(engines, Path(temp).resolve() / str(pairs), pairs) for pairs in (56, 499)
        ]
    print(
        json.dumps(
            dict(
                platform=platform.platform(),
                sqlite=sqlite3.sqlite_version,
                executable_bytes={mode: exe.stat().st_size for mode, exe in engines.items()},
                repeats=REPEATS,
                debounce_ms=DEBOUNCE_MS,
                method="Sequential watchers (previous, new), same root and separate copies of one closed "
                "v2/v3/v4 seed indexed by previous; provider and worker0 rewritten before each launch. Startup, "
                "first body edit and first projection (including any automatic migration) reported separately. "
                "One warmup cycle excluded from medians, then repeated identical saves, body "
                "edits, export rename/restore, worker0 rewire to other, old provider edit excluding worker0 "
                "and view0, and rewire back. Each cycle restores original bytes. Wall ms span write through "
                "stdout receipt including debounce; index_ms is native time. Current watcher RSS bytes "
                "(Windows working set, Unix RSS) sampled after replies. SQL, RSS, file size and idle checks "
                "untimed. checkpoint_bytes is UTF-8 lifecycle_sources.checkpoint only. wal_bytes_added is "
                "physical WAL file growth per save (including any WAL header), not disk I/O. An independent "
                "reader pins the empty WAL before launch through all samples to prevent checkpoint rewind. "
                "wal_frames counts SQLite page images excluding the file header. On Windows, "
                "GetProcessIoCounters measures watcher writes per save (including stdout) and the reader's "
                "final TRUNCATE checkpoint separately. OS transfer counts are not device-level writes. "
                "db_bytes is the main DB after watcher exit and WAL checkpoint/TRUNCATE, without VACUUM. "
                "Untimed checks at startup and every save compare source identity, revisions, graph, SQL, "
                "evidence and checkpoint facts/edges; verify file hashes, available stamp lengths, fact "
                "digests, v3/v4 graph digest and source_version/content_hash independently (v2/v3 canonical "
                "manifest or v4 chunk tree). Inferred work counters for legacy binaries count the full "
                "manifest at startup and per commit, and one fact write per cache write; otherwise counters "
                "are reported. "
                "warm_cycles sums all seven samples per measured cycle before taking medians. "
                "Ratios are new / previous medians where denominator is nonzero.",
                projects=projects,
            ),
            indent=2,
        )
    )
