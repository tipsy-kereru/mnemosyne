"""Compare native project caches: python scripts/bench/native_project_cache.py PREVIOUS_EXE NEW_EXE."""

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
from statistics import median
from time import perf_counter_ns

from native_project_incremental import CASES, FANOUT, REPEATS, corpus, snapshot, verify

if os.name == "nt":
    import ctypes
    from ctypes import wintypes

    class MemoryCounters(ctypes.Structure):
        _fields_ = [
            ("cb", wintypes.DWORD),
            ("PageFaultCount", wintypes.DWORD),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("remaining", ctypes.c_size_t * 7),
        ]

    memory_info = ctypes.WinDLL("psapi", use_last_error=True).GetProcessMemoryInfo
    memory_info.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
    memory_info.restype = wintypes.BOOL


# Linux can include the parent's pre-exec RSS in wait4. Spawn from a small, clean
# interpreter, not the benchmark process holding the previous SQL graph.
UNIX_RUN = """
import os, sys, time
args = sys.argv[1:]
start = time.perf_counter_ns()
pid = os.posix_spawn(args[0], args, os.environ)
_, status, usage = os.wait4(pid, 0)
elapsed = time.perf_counter_ns() - start
print('\\n', elapsed, usage.ru_maxrss)
sys.exit(os.waitstatus_to_exitcode(status))
"""


def measure(command, root, env):
    if os.name == "nt":
        start = perf_counter_ns()
        with subprocess.Popen(command, cwd=root, env=env, stdout=subprocess.PIPE) as proc:
            output, _ = proc.communicate()
            elapsed = perf_counter_ns() - start
            if proc.returncode:
                raise subprocess.CalledProcessError(proc.returncode, command, output)
            # Retain the native process handle through the post-exit high-water query.
            counters = MemoryCounters(ctypes.sizeof(MemoryCounters))
            if not memory_info(proc._handle, ctypes.byref(counters), counters.cb):
                raise ctypes.WinError(ctypes.get_last_error())
            peak = counters.PeakWorkingSetSize
    else:
        raw = subprocess.check_output(
            [sys.executable, "-S", "-c", UNIX_RUN, *command], cwd=root, env=env
        )
        output, metrics = raw.rstrip().rsplit(b"\n", 1)
        elapsed, rss = map(int, metrics.split())
        peak = rss if sys.platform == "darwin" else rss * 1024
    assert peak > 0, (command, peak)
    return json.loads(output), elapsed / 1e6, peak


def verify_cache(case, mode, stats):
    if mode == "new_full_scan":
        assert stats["hashed_files"] == stats["total"], stats
    elif case == "initial":
        assert stats["hashed_files"] == stats["cache_writes"] == stats["total"], stats
        assert stats["cache_reads"] == 0, stats
    elif case == "unchanged":
        assert stats["hashed_files"] == stats["cache_reads"] == stats["cache_writes"] == 0, stats
    else:
        assert stats["hashed_files"] == stats["cache_writes"] == 1, stats
        assert 0 <= stats["cache_reads"] <= 1 + 2 * FANOUT, stats


def benchmark(engines, root, pairs):
    folder = root / "corpus"
    files, affected, size = corpus(folder, pairs)
    env = dict(os.environ, HOME=str(root), USERPROFILE=str(root), MNEMOSYNE_HOME=str(root))
    seed = root / "seed.db"

    def setup(*args):
        command = [engines["previous"], *args, "--db-path", seed]
        return subprocess.check_output(command, cwd=root, env=env, timeout=30)

    setup("graph", "init")
    scope = json.loads(setup("project", "register", folder, "--name", "Bench"))["scope_id"]
    results = {case: {} for case in CASES}
    dbs = {mode: root / f"{mode}.db" for mode in (*engines, "new_full_scan")}
    for trial in range(REPEATS):
        for mode in engines:
            shutil.copyfile(seed, dbs[mode])
        before = Counter()
        for case, source in CASES.items():
            modes = list(engines)
            if case == "unchanged":
                shutil.copyfile(dbs["new"], dbs["new_full_scan"])
                modes.append("new_full_scan")
            else:
                (folder / "provider.py").write_bytes(source)

            samples = {}
            for mode in reversed(modes) if trial % 2 else modes:
                control = mode == "new_full_scan"
                exe = engines["new" if control else mode]
                command = [
                    exe,
                    "ingest",
                    "index",
                    folder,
                    "--code",
                    "--project-graph",
                    "--db-path",
                    dbs[mode],
                ]
                if control:
                    command.append("--full-scan")
                samples[mode] = measure(command, root, env)

            # Verify only after timing the entire pair. Both builds use selective projection.
            for mode in modes:
                stats, ms, peak = samples[mode]
                db = dbs[mode]
                graph, sql = snapshot(db, scope, before)
                verify(case, True, files, affected, stats, sql)
                # snapshot normalizes provenance revisions; compare the complete active keys too.
                with closing(sqlite3.connect(db)) as conn:
                    active = set(
                        conn.execute(
                            "SELECT source_id,revision,kind,target_id FROM lifecycle_evidence WHERE active=1"
                        )
                    )
                if mode == "previous":
                    expected_graph, expected_active, expected_sql = graph, active, sql
                else:
                    verify_cache(case, mode, stats)
                    assert graph == expected_graph, (
                        mode,
                        case,
                        "graph or evidence payload mismatch",
                        next(
                            k
                            for k in graph.keys() | expected_graph.keys()
                            if graph.get(k) != expected_graph.get(k)
                        ),
                    )
                    assert active == expected_active, (mode, case, "active evidence IDs differ")
                    assert sql == expected_sql, (mode, case, sql, expected_sql)
                stats["affected"] = len(stats["affected"])
                row = results[case].setdefault(
                    mode, dict(stats=stats, sql=sql, samples_ms=[], peak_rss_bytes=[], db_bytes=[])
                )
                assert (stats, sql) == (row["stats"], row["sql"]), (mode, case, stats, sql)
                row["samples_ms"].append(ms)
                row["peak_rss_bytes"].append(peak)
                row["db_bytes"].append(db.stat().st_size)
            before = expected_sql

    for result in results.values():
        for row in result.values():
            row["median_ms"] = median(row["samples_ms"])
            row["median_peak_rss_bytes"] = median(row["peak_rss_bytes"])
            row["median_db_bytes"] = median(row["db_bytes"])
        result["new_over_previous"] = result["new"]["median_ms"] / result["previous"]["median_ms"]
    return dict(
        language="Python",
        files=len(files),
        bytes=size,
        direct_users=FANOUT,
        indirect_users=FANOUT,
        seed_bytes=seed.stat().st_size,
        results=results,
    )


if __name__ == "__main__":
    if len(sys.argv) != 3 or not __debug__:
        raise SystemExit(
            "Usage: python scripts/bench/native_project_cache.py PREVIOUS_EXE NEW_EXE (assertions required)"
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
                repeats=REPEATS,
                executable_bytes={mode: path.stat().st_size for mode, path in engines.items()},
                method="Alternating --code --project-graph defaults on copies of one closed registered seed. "
                "Provider scale(x): x*2 -> unchanged -> x*7 -> shift(x): x*7, constant size. "
                "New --full-scan runs on a separate copy immediately after initial indexing. "
                "Wall ms include native launch through exit, not setup, decoding or SQL checks. "
                "Peak RSS bytes are native PeakWorkingSetSize on Windows or wait4 ru_maxrss on Unix. "
                "DB bytes are closed file sizes; new_over_previous is the ratio of median times. "
                "Affected is a count. Compared graph IDs, semantics and active evidence keys and payloads "
                "at every step, excluding graph timestamps and version.",
                projects=projects,
            ),
            indent=2,
        )
    )
