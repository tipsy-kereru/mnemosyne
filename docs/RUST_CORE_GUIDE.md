# Rust Core Extension Guide

## Overview

The default `mnemosyne-core` Cargo library uses bundled SQLite without Python or a CLI parser. Use `mnemosyne_core::query`, `write`, `apply`, `ingest`, `project` and `scope` in process. Writes take explicit paths and JSON values rather than stdin or request filenames. `Watch::run` sends JSON lines to a callback. These are trusted local operations, not a substitute for client authorization.

Build the standalone client with `--features cli`. Build the Python adapter separately with `--no-default-features --features host-sqlite` (the maturin default); its connections belong to Python, not the bundled SQLite runtime.

A core with `WIKI_INDEX_FORMAT = 1` renders the regular Wiki index. Python selects and sorts pages and preserves manual notes on write. Python renders the index if no compatible wheel is present; errors during rendering are not silently retried.

Graph and database functions are low-level APIs for trusted local callers. A scope filter does not authorize a request. Never pass agent input directly to `execute_query`, which accepts arbitrary SQL. Use the Python lifecycle API for changes to a live knowledge store. [Migration criteria (Korean)](EXPERIENCE_GOVERNANCE_ROADMAP.ko.md)

`LIFECYCLE_FORMAT = 2` selects Rust graph writes and lifecycle decisions. With `SQLITE_DRIVER_FORMAT = 1`, `rusqlite` also prepares statements and runs the transaction on the **same** SQLite handle. The wheel uses SQLite's extension API, not a second copy of SQLite. Temporary triggers, authorizers, WAL locks, backups and `:memory:` therefore refer to the same database. Python opens and closes the connection and still handles schema preparation and Wiki publication.

With `GRAPH_READ_FORMAT = 2`, `KnowledgeGraph` uses that handle for entity, relation and history reads, FTS5 and LIKE search, scope trees, shortest paths and graph statistics. Python parses modifiers, resolves scope IDs, normalizes search terms, builds the public results and adds scope statistics. An older or absent wheel uses Python. Native errors are not retried through Python; the existing FTS-to-LIKE fallback still applies.

Path queries prefer a visible entity ID, otherwise considering every visible match by name. Directed breadth-first traversal uses SQLite indexes in one snapshot, in source ID and then relation ID order. Parallel edges report the lowest visible relation ID's label. Statistics count all visible relation rows but compute density from distinct directed pairs. These operations neither read nor rebuild the NetworkX cache. Compare public API latency and result digests with `python scripts/bench/graph_reads.py` in separate processes for each wheel.

Projection formats 1–3 initialize tracking tables, indexes and triggers in the first projection transaction, including a full pass over existing data. Incremental projections merge **all sources** supporting the affected targets. When an already visible node is known to stay visible, its incident edges need no work unless they changed independently. Hiding or restoring a node still rechecks dependent edges. `replace` still takes a **complete source**, not a patch.

New databases use ordered job keys and a smaller evidence index. Normal edits preserve existing tables. To upgrade a standard layout, run `mnemosyne-native graph migrate --db-path ./knowledge.db` during a maintenance window. Rebuilding jobs and evidence holds the writer lock and streams rows from a verified `pre-history` backup into the freed pages. Allow space for the backup, transaction journal and temporary sorting; the migration does not shrink the database file. Custom dependencies can prevent the rebuild. Index-only maintenance does not create a backup. Upgrade all writers before migrating; older binaries cannot write the new job layout. Use `lifecycle inspect` to read full historical version tokens.

Projection formats 2 and 3 switch to full projection when directly affected entity and relation keys (including removals) reach 90% of both the managed key count and the previous live graph row count. The probes stop at a limit proportional to the change size, before expanding incident edges. This is a conservative heuristic, not a universal crossover. Both paths share merge and history rules. Format 1 remains incremental.

Neither the base package nor the standalone binaries require NetworkX. Without a Rust wheel, Python uses the same directed path tie-breaking and computes weak components from visible rows. Experience recall groups links only between records with identical audiences. To compare first path latency, process memory, warm reads and collaboration grouping, run `python scripts/bench/networkx_dependency.py` in a fresh process per build, keeping the Rust wheel identical or absent on both sides.

Only `kg.nx_graph` needs the optional `networkx` extra (`pip install -e ".[networkx]"` from a checkout). This unfiltered view is built on first access. Use scoped query APIs for access control. Format 3 skips cache deltas until that first request; older callers that omit `emit_delta` still receive them. Once active, the cache consumes a delta or a full-refresh marker after commit. Re-read `kg.nx_graph` after writes: an unknown format, another connection's commit or untracked local writes can replace the view.

With the extra installed, run `python scripts/bench/networkx_cache.py` once per build to compare fresh-process startup, resident memory, warm replacements without a requested view, and first access to the view. The projection and SQLite driver benchmarks also require the extra and explicitly load the view before timing writes.

Run `python scripts/bench/projection.py` in separate processes for each native SQLite wheel. It measures warm `replace` calls through commit and graph refresh, excluding `observe` and initial setup. Case labels count entities, not edges. Compare `path`, result digests and timings.

`KnowledgeGraph` loads the installed core into a fresh connection and immediately disables extension loading. Direct native calls on a fresh `sqlite3.Connection` require `cache = mnemosyne_core.install_sqlite_driver(conn)` first; release `cache` before closing. Use the documented Python API for application code. If Python lacks the extension-loading API, graph writes use Python. Older lifecycle wheels use the Python fallback. If installation or a write fails, the error propagates without retry. The wheel's standalone native SQL functions also require extension loading.

For a same-machine comparison, run `python scripts/bench/sqlite_driver.py` in separate processes with each wheel installed. It reports microseconds for a single update (averaged over ten writes), replacement of 100 entities and 99 relations, and duplicate job replay. Three warm-ups precede 20 samples per case, on disposable WAL and in-memory databases. Compare the `driver` and `sqlite` fields before interpreting results.

## Native MCP server

Run `mnemosyne-native mcp serve --db-path FILE` with a trusted local client. Omit the path for the default local graph. The server uses one existing database per session and never creates or migrates it. Use `graph init` or `graph migrate` separately. JSON-RPC requests are newline-delimited UTF-8 (8 MiB per line).

Available `mnemosyne_` tools: `search`, `query`, `get_entity`, `list_entities`, `stats`, `create_entity`, `update_entity`, `create_relation`, `add`, `update`, `extract`, `wiki_status`, `wiki_lint`, `wiki_rebuild`, `wiki_prune`, `ask`, `chat`. Graph writes default to channel `mcp`. Updates preserve scope and channel. Creating or changing a requirement, decision, risk, conflict, blocker or release returns `review_pending` without writing unless `auto_write: true` is explicitly authorized. This is not an authentication boundary. Only give trusted clients access: they can read local files, fetch public URLs and publish Wiki pages.

### Questions and conversations

```sh
mnemosyne-native ask "Who calls parse_config?" --db-path graph.db --project demo
mnemosyne-native chat "What is AuthService?" --db-path graph.db
mnemosyne-native chat "What does it call?" --session-id SESSION_ID --db-path graph.db
```

`ask` is read-only. `chat` requires an existing DB and saves both turns together, returning `session_id` and the assistant's `turn_id`. Resume inherits the original `project`, `scope_id` and `source_channel`; a mismatch or archived session is rejected. History uses the last 10 turns (`MNEMOSYNE_CHAT_CONTEXT_TURNS`, maximum 100). Known credential formats are masked and each turn is capped at 16 KiB. Protect the DB. Unscoped document trees are excluded when filtering.

Without a model or on model failure, `degraded: true` means the answer is structured retrieval evidence. For prose, pass `--model-command PATH` to `ask`, `chat` or `mcp serve`. The trusted executable receives `{system,question,context}` as a JSON line on stdin and returns `{"answer":"... [entity:id]"}`. The server never accepts executable paths from tool arguments. Only retrieved entity, relation and excerpt IDs can become citations.

Alternatively, set `MNEMOSYNE_LLM=local` (default `http://127.0.0.1:8080/v1`) or `MNEMOSYNE_LLM_BASE_URL` for OpenAI-compatible chat completions via curl. Optional: `MNEMOSYNE_LLM_MODEL`, `MNEMOSYNE_LLM_API_KEY`, `MNEMOSYNE_LLM_MAX_TOKENS`, `MNEMOSYNE_LLM_TIMEOUT` (seconds). Only configure trusted destinations: the model receives the question, selected evidence and recent conversation. No automatic hosted provider or redirect fallback.

### Native ingestion and Wiki

```sh
mnemosyne-native ingest add ./notes --db-path graph.db --wiki-root ./wiki --dry-run
mnemosyne-native ingest add --text "TODO: review" --db-path graph.db --raw-root ./raw
mnemosyne-native ingest update ./raw --db-path graph.db --prune
mnemosyne-native ingest extract ./src --db-path graph.db --domain coding --incremental
mnemosyne-native wiki rebuild --db-path graph.db --wiki-root ./wiki
mnemosyne-native wiki doctor --db-path graph.db --wiki-root ./wiki
```

Use an initialized graph **without lifecycle revisions**. Remove `--dry-run` to commit per file. `update --stats` only compares hashes; `--prune` removes missing cache entries, not old facts. Unscoped long text also gets a searchable summary tree. Public HTTP(S) requires curl and UTF-8; URL snapshots default to `~/mnemosyne/raw`. Inline snapshots require `--raw-root`. Protect snapshots: they are not redacted. Wiki publication requires `--wiki-root` during ingestion; `--wiki-excerpts` includes masked text. If publication fails after commit, retry `wiki rebuild`. `wiki prune` only plans unless `--apply-tombstones` is given.

Extraction uses local rules (`daily`, `legal`, `coding`) and Tree-sitter by default. CLI-only `--model-command PATH` runs a trusted executable per masked chunk, including during previews. It reads one JSON object `{domain,schema_hint,text}` on stdin and returns `{entities:[{id,type,name}],relations:[{source_id,target_id,relation_type}]}` on stdout. `MNEMOSYNE_LLM_TIMEOUT` defaults to 300 seconds. Masking cannot guarantee secrecy.

## Standalone graph CLI

`mnemosyne-native` uses bundled SQLite, not Python or the extension wheel. Build from the repository root with a stable Rust toolchain and a C compiler:

```sh
cargo build --manifest-path mnemosyne-core/Cargo.toml --locked --release --no-default-features --features cli --bin mnemosyne-native
mnemosyne-core/target/release/mnemosyne-native graph stats --db-path ./knowledge.db
mnemosyne-core/target/release/mnemosyne-native graph query 'entity:task[*]@project:alpha' --db-path ./knowledge.db
mnemosyne-core/target/release/mnemosyne-native graph search 'budget' --db-path ./knowledge.db
mnemosyne-core/target/release/mnemosyne-native graph path start end --db-path ./knowledge.db
```

The separate release asset is named `mnemosyne-native-<platform>` (`.exe` on Windows). Its version is the **core** version. The normal installer still installs the full application.

Use a local knowledge graph, not an evidence or experience DB. Graph queries open an existing file read-only, defaulting to `~/mnemosyne/graph/knowledge.db` with the legacy path fallback. Each query sees one snapshot including committed WAL changes. SQLite may need access to WAL sidecars. An absent FTS index uses LIKE.

`graph query` supports `entity:`, `relation:`, `path:`, `scope:` and `search:`. `search:` does not index `line_start`, `line_end`, or the `revision` and code line locators such as `L10-L20` of the first four `evidence` entries in entity properties; `graph migrate` rebuilds an older index once. It detects the current project in the **selected DB**; `--project NAME` overrides detection and `--global` disables it. The `search` and `path` shortcuts do not auto-select a project. Statistics are global. Filters are not authorization. Explicit `@channel:work-slack` returns `slack_isolated` and exit 2; invalid modifiers fail instead of broadening the query.

### Local writes and lifecycle

Always specify `--db-path` for writes and lifecycle commands. Only `graph init` creates a new graph; it refuses to overwrite one.

- `mnemosyne-native graph backup --db-path ./knowledge.db` saves a complete SQLite snapshot including committed WAL data as `knowledge.db.backup-<id>.bak`. Protect it like the original: it includes private tables, not just visible entities.
- `mnemosyne-native graph migrate --db-path ./knowledge.db` takes its own `knowledge.db.pre-lifecycle-<id>.bak` before upgrading a recognized pre-lifecycle graph. No separate backup command is required. It holds the writer lock through verification and schema changes. If the DDL fails, the verified backup remains and the schema rolls back. An intact current graph returns `current` with `backup_path: null`; a partial lifecycle installation is rejected.
- To restore, copy the verified `backup_path` to a **new, unused path**. Never overwrite a live DB or reuse its WAL sidecars. Open the copy with the appropriate app version or migrate the copy. The full app uses the same Rust migration with `GRAPH_MIGRATION_FORMAT = 1` and initializes long-document, chat and Slack tables separately. Older wheels and Python-only installs retain the Python migration.

```sh
mnemosyne-native graph init --db-path ./new.db
echo '{"action":"create","kind":"entity","id":"a","type":"task","name":"Plan"}' | mnemosyne-native graph write - --db-path ./new.db
mnemosyne-native lifecycle apply observe.json --db-path ./new.db
mnemosyne-native lifecycle apply extracted.json --db-path ./new.db --wiki-root ./wiki
mnemosyne-native lifecycle rebuild --db-path ./new.db --wiki-root ./wiki
mnemosyne-native lifecycle status --db-path ./new.db
mnemosyne-native lifecycle inspect source meeting:123 --db-path ./new.db
```

`graph write` takes one UTF-8 JSON file or `-` for stdin. Use `create` or `update` with `kind`, `id` and a complete `properties` object (optional on create). Entities require `type` and `name`; updates can skip an identical `source_content` with `skip_if_unchanged: true`. New relations require `source_id`, `target_id` and `relation_type`; updates cannot rewire them. Set `scope_id` and `source_channel` only on creation. Endpoints must be live and in the same scope. Isolated, tombstoned and lifecycle-managed records cannot be edited directly.

For managed evidence use the [same v1 requests](../README.md) (`observe`, `replace`, `delete`, `approve`, `execute`) with `lifecycle apply FILE` or `apply -`. Replaying the same `job_id` and request is safe. `inspect` is operator history, including withdrawn evidence, not an answer API. Run only with trusted local access; `actor` is not authentication.

### Projects and scopes

```sh
mnemosyne-native project register . --name alpha --db-path ./knowledge.db
mnemosyne-native project show alpha --db-path ./knowledge.db
mnemosyne-native scope create topic Notes --parent-id "$PROJECT_SCOPE_ID" --db-path ./knowledge.db
mnemosyne-native scope create session Today --parent-id "$TOPIC_ID" --db-path ./knowledge.db
mnemosyne-native scope visible "$TOPIC_ID" --db-path ./knowledge.db
```

Use the returned `scope_id` from registration, then `id` from scope creation. Both accept `--metadata` as a JSON object. Registration hashes the canonical directory path, creates one root atomically and reuses its ID on retry. `project list` and `show [NAME_OR_HASH]` count direct visible entities only. Omit the identifier for the detected project. `project migrate` backfills unregistered scopes containing visible entities; it does not upgrade the DB schema. `project unregister NAME_OR_HASH` preserves the scope and its records.

`scope create project NAME` creates an unregistered root. Topics require a project parent; sessions require a topic or session. Use `scope get ID`, `find NAME [--scope-type TYPE]`, `children`, `siblings`, `ancestors`, `descendants` or `visible` (IDs, including `null` for global). The CLI excludes `work-slack`. **`scope delete ID` moves entities and relations into global scope**, potentially making them visible across projects. Children require `--cascade`. The entire operation fails if the subtree includes a registration, lifecycle source, managed record or isolated data.

`KnowledgeGraph` uses this Rust registry with `GRAPH_REGISTRY_FORMAT = 1`; older or absent wheels use Python. Compare process startup and warm operations separately with `python scripts/bench/native_registry.py PACKAGED NATIVE`.

### Local document indexing

```bash
mnemosyne-native graph init --db-path ./documents.db
mnemosyne-native ingest index ./notes --exclude ./notes/private --db-path ./documents.db --dry-run
mnemosyne-native ingest index ./notes --exclude ./notes/private --db-path ./documents.db
mnemosyne-native graph search "release" --db-path ./documents.db
```

Use a **dedicated current graph**. The first commit starts lifecycle tracking: unversioned `ingest add/update` will then refuse that DB. This local command stores resolved paths, headings and **body text** as searchable evidence, including previous versions in history and backups. Common credential patterns are masked before splitting, not a guarantee of secrecy. Protect the DB and any published Wiki. No provider, raw copy, automatic Wiki publication or semantic entity extraction is involved.

- One file or a directory of UTF-8 `.md`, `.markdown` and `.txt` files. Hidden dot paths, links, generated Wiki pages and repeatable `--exclude PATH` subtrees are skipped. Markdown uses ATX headings; text uses a single section. Each document `contains` section parts of up to 1,200 characters (50 MiB and 5,000 parts per file).
- Default scope is global, channel `cli`. Use `--scope-id ID` and `--source-channel CHANNEL` consistently; matching simple Markdown frontmatter values are required if present. Missing or isolated scopes and `work-slack` are rejected. These filters are not access controls.
- `--dry-run` only reports counts. Reruns compare SHA-256 and processing versions, not timestamps. `entities` and `relations` count replacement inputs only. Each changed file commits independently; fix errors and rerun. Missing or renamed files do **not** delete existing sources. Use `lifecycle rebuild` explicitly to refresh a Wiki.
- `mnemosyne ingest index` uses the same engine with `GRAPH_DOCUMENT_FORMAT = 1`, otherwise Python. The wheel also accelerates file discovery, snapshots and chunking in `ingest add/update` and Markdown splitting for long documents. `python scripts/bench/native_documents.py PACKAGED NATIVE` compares equal local indexing work, not provider calls. The old packaged app runs the current Python indexer via `-c` because it lacks this command.

### Code indexing

```bash
mnemosyne-native ingest extract ./src
mnemosyne-native graph init --db-path ./code.db
mnemosyne-native ingest index ./src --code --exclude ./src/vendor --db-path ./code.db --dry-run
mnemosyne-native ingest index ./src --code --exclude ./src/vendor --db-path ./code.db
mnemosyne-native graph query 'relation:calls' --db-path ./code.db
```

`ingest extract` prints declaration JSON without a DB. Treat it as source: it may contain signatures, defaults and docstrings. `--code` selects only `.py`, `.js`, `.jsx`, `.ts`, `.tsx`, `.go` and `.rs` instead of text. Recursive discovery skips dot paths, links, `node_modules`, `target`, `venv` and `__pycache__`. No code execution or model calls. Use UTF-8 files up to 2 MiB for standalone extraction and indexing. A syntax error or more than 5,000 declarations, imports and calls rejects that file's replacement, preserving the previous revision; the file is listed in `skipped_files` and the other files are still indexed. A project graph also skips files over 2 MiB this way and keeps a new skipped file out of the graph. Parse failures are remembered by content hash in `lifecycle_project_skipped`, so later scans do not parse the same bytes again; a changed file, `--full-scan` or a release that updates the parser retries it. TypeScript import types such as `f<typeof import("m")>()`, which the bundled grammar misreads, are parsed with the import masked and are not recorded as imports. The same per-file lifecycle, scope, history and backup rules as text indexing apply.

The graph stores paths, identifiers, dependency names and line numbers, not source bodies, docstrings or argument values. `module` nodes own `defines` and `imports`. `calls` points to a unique bare function in that file when possible, otherwise a `call_target` reference. This is syntax, not runtime dispatch or cross-file linking. Same-named symbols in different files remain separate.

With a `GRAPH_CODE_FORMAT = 1` wheel, `TreeSitterExtractor`, the coding pipeline and `mnemosyne ingest extract` use the Rust grammars. Their existing output stays compatible; `--code` additionally indexes methods and dependencies. Without this wheel the existing extraction API uses the optional Python bindings or its limited regex fallback; **code indexing requires the wheel or standalone CLI**. Compare uncached extraction and process startup separately with `python scripts/bench/native_code.py NATIVE`.

### Project dependency graph

```bash
mnemosyne-native graph init --db-path ./project.db
mnemosyne-native project register ./repo --name demo --db-path ./project.db
mnemosyne-native ingest index ./repo --code --project-graph --db-path ./project.db --dry-run
mnemosyne-native ingest index ./repo --code --project-graph --db-path ./project.db
mnemosyne-native graph query 'relation:depends_on' --project demo --db-path ./project.db
```

Use the exact registered root. Its scope is automatic; a different scope or mixing per-file `--code` indexing in this scope is rejected. Registered subprojects are excluded. The app CLI and `index_documents(..., code=True, project_graph=True)` require a `GRAPH_PROJECT_CODE_FORMAT = 1` wheel.

`depends_on` points from a consuming file to its provider, `imports_symbol` from a module to an imported declaration, and `calls` from a caller to its target. Module names are root-relative paths. Static links include Python package and relative imports, relative ES modules in JS/TS, Go packages and the root `go.mod` module, and Rust file modules and `use`. A spelling match alone is insufficient. External, ambiguous or dynamic calls can remain references. This is not compiler type inference or runtime tracing.

**A successful complete scan removes deleted or excluded files from the current snapshot.** Parse or commit failures preserve the previous revision and cache together. On edits the index compares exported symbols and module paths, including previously missing or ambiguous import candidates. File additions or deletions, Rust module changes or Go package changes can load a whole language's structures.

Each invocation reconciles the complete file list and metadata. Matching identity, size, modification time and change time allow hash reuse. Missing or coarse change times force a read. Metadata-only changes refresh the cache without advancing the graph revision. The first write converts an old inline cache to per-file rows. `--dry-run` writes neither cache nor graph.

- Repeat `--changed src/main.py` to force hashes for root-relative file paths from a watcher. Absolute paths and `..` are rejected.
- `--git-changes` adds staged, unstaged and untracked paths from Git. It requires the exact worktree root and fails on Git errors. Neither option narrows discovery: missed edits, reversions and deletions still count. `.gitignore` does not exclude a file from indexing.
- `--full-scan` hashes every code file. Use it on filesystems that preserve or delay metadata updates. Unchanged content still skips parsing.
- A Python graph connection or watcher can reuse Tree-sitter trees for up to 32 files. On first import, only the largest eligible 32–256 KiB file that fits in spare cache space is retained. It is evicted before recent edits. For larger edits, the cache can retain a compressed source snapshot. Stored sources are limited to 256 KiB per file and 512 KiB total, with at most 65,536 syntax nodes in total. These limits exclude temporary buffers for parsing and decompression. Files too large to cache are still parsed. Repeated Python edits can also reuse extracted facts for at least 32 KiB of complete top-level statements before the edit if both their text and syntax are unchanged. When later edits leave at least 32 KiB of statements between that prefix and the edit, the prefix moves to the edit. A Python file whose tree exceeds the node limit keeps only its source and prefix. Its next edits parse only the statements after the prefix if the remaining text starts at column 0 and cannot continue the previous statement (for example, with `else:`). Otherwise the whole file is parsed. Its stored prefix facts count toward the node limit. Neither source nor trees are written to SQLite.
- After an unchanged full check, the watcher retains one verified source snapshot. It considers the largest file over 256 KiB and up to 1 MiB if it has a matching tree or a small compressed parse (under 32 KiB) and its source fits compressed. Otherwise it uses the largest eligible 32–256 KiB file. The watcher starts preparing that file's tree on a background thread after startup, reusing a matching tree from the same Python connection when available. If the first notification is for that file alone, the watcher waits for this tree during debounce. It still reads and validates the live file before committing.
- When reusing a verified Python tree, the same background thread also prepares a prefix of complete statements in memory. Changes to the prefix text or syntax invalidate it. The watcher does not open the live file early, so an editor can still replace it atomically while saves are being grouped.
- After debounce and path checks, the watcher considers a separate reader for a single previously indexed file of at least 192 KiB if its prior parse is not in memory. It overlaps the read with verification only for stored parses of at least 32 KiB compressed or 512 KiB as plain JSON. Large comment-heavy files with small parses need no extra thread. Unchanged content discards the speculative result; a damaged prior parse triggers a full rebuild only on a content change.
- For incremental project commits on WAL databases with pages up to 4 KiB, the default 1,000-page checkpoint interval temporarily becomes 4,096 pages. On SQLite 3.51+, at 3,840 or more frames with no backfill, a watcher can run a passive checkpoint during idle time after reporting a commit. Consecutive edits can defer this work until 4,096 frames, with a temporary automatic fallback at 4,352 pages. If a completed burst checkpoint takes between one and two times the remaining debounce time, the watcher can start the next one after 3,328 frames. It returns to larger batches when more than a quarter of the time is left over, the watcher goes idle, or the checkpoint takes at least twice the available time. This avoids repeating expensive syncs more often when a shorter interval is unlikely to help. An already due batch takes priority and can overlap checkpointing with parsing. Dry runs and unchanged scans do not schedule it. Readers can delay checkpointing, so these thresholds are not size limits. Other intervals, including zero, and commit durability are unchanged.
- Large initial and full scans read and parse files concurrently, with at most eight workers. Errors are reported in discovery order. SQLite writes remain serialized. On a large first import into an empty graph, the writer consolidates the FTS5 search index before commit so subsequent edits need not finish the initial merge.
- Python equivalents on a `GRAPH_PROJECT_CACHE_FORMAT = 1` wheel: `changed_paths=[...]`, `git_changes=True`, `full_scan=True`.
- `hashed_files`: code files hashed during discovery, excluding the root `go.mod` and precommit validation. `cache_reads` counts structures decoded from SQLite. `cache_writes` counts file rows written for content changes or rebuilds, excluding stamp-only refreshes and removals. `fact_writes` counts the subset that also writes parsed structures.

- `affected`: changed or removed files and direct and transitive reverse dependents in the old and new graphs.
- `parsed_files` / `relinked_files`: fresh parses and files linked in the new snapshot. Indirect dependents need not be relinked.
- `entities` / `relations` / `retired`: new entity and relation evidence rows and prior rows made inactive, or projected counts on `--dry-run`. `dependencies` and `cross_file_calls` are project totals.

A content-only edit advances the source version but unchanged evidence keeps its last changed `revision`. When replaying `lifecycle inspect` versions, a token with `retired` removes those keys before adding that revision's evidence; a token without it replaces the entire set. Use `active=1`, not the latest revision number, for current evidence. Projection tracking upgrades automatically in the first incremental commit. External `replace` requests still require a complete evidence set.

`python scripts/bench/native_project_graph.py PREVIOUS_EXE NEW_EXE` compares initial, unchanged and provider-edit runs against per-file indexing. The previous path has no linker; this is not a same-feature language speedup.

`python scripts/bench/native_project_incremental.py PREVIOUS_EXE NEW_EXE` runs both executables in project mode. It measures initial, unchanged, body-edit and exported-function rename times and database growth at two sizes, checking clean rebuilds and alternating old/new writers.

`python scripts/bench/native_project_cache.py PREVIOUS_EXE NEW_EXE` compares runtime, peak resident memory and database size against the previous incremental-projection build. It includes an unchanged `--full-scan` control and compares current graph rows and active evidence.

### Watch mode

```sh
mnemosyne-native ingest watch ./repo --db-path ./project.db --exclude ./repo/vendor
```

Run in the foreground at the registered root; stop with Ctrl-C. `mnemosyne ingest watch` uses the same Rust watcher with a `GRAPH_PROJECT_WATCH_FORMAT = 1` wheel. Use the same `--exclude` paths and `--source-channel` as for `ingest index --code --project-graph`. Watch writes to the graph; preview the scope with the one-shot command and `--dry-run` first.

The watcher subscribes before hashing the whole project. It groups repeated saves for `--debounce-ms` (default 25, range 1–5000) and rechecks the reported paths, including both sides of a file rename when known. Directory moves, ambiguous events, overflow, external database writes and restarts trigger full reconciliation. A full content check every `--reconcile-secs` (default 300, range 1–86400) also repairs silent event loss. Notifications are not a durable log: intermediate saves may merge, and missed changes can remain invisible until that check. Restart if you move or replace the watched root.

Each stdout line is JSON. `ready` follows the initial commit; startup failure exits instead. `indexed` includes `mode` (`paths` or `full`), `reason`, `stats` and `index_ms` excluding the debounce wait. A failed update emits `error` with a message, keeps the last committed graph and retries the full project at the next batch or interval. A file that cannot be parsed is not a failed update: it is listed in `stats.skipped_files`. `python scripts/bench/native_project_watch.py NATIVE` compares fresh CLI runs with a resident watcher, including save-to-reply latency and checking active evidence.

Each watcher retains file hashes, dependency edges and their reverse index. It keeps up to 256 recently used file structures, skipping oversized batches. `stats.graph_cache_hit` reports reuse of the previous graph, `cache_hits` counts file structures served from memory and `cache_reads` counts structures decoded from SQLite. A same-content save can hit the graph without needing any file structures.

External writes, failed batches, notification loss, periodic checks and restarts reload the checkpoint from SQLite. Large parsed structures are stored separately from file hashes, stamps and outgoing dependencies. Existing inline structures move on the next content edit, not on reopen. Moving an unchanged parse does not count as a new `fact_writes` entry. Large structures can be compressed on write. Older writers may rebuild the cache when they need a separated or compressed structure. The source row holds a small summary, not a second copy of the graph. Reload checks the project hash and dependency digest. Each structure is verified on demand against its uncompressed digest; missing, unreadable or mismatched data forces a rebuild from disk. Bulk indexing can temporarily raise SQLite's default page cache to at most 128 MiB, without overriding custom sizes.

The first committed project edit upgrades a v2 or v3 checkpoint to v4 in the graph transaction. A preview or unchanged scan does not upgrade it. The v2 upgrade also fills in dependencies. Source IDs and evidence history survive the upgrade, but compare project `content_hash` and `source_version` only within one extractor version: the digest algorithm changed.

V4 groups files in path order into 32-entry leaves of a SHA-256 tree. With a stable path set the watcher rehashes only edited leaves and their ancestors. The root includes the Go module. Adding, removing or renaming a file or reloading a checkpoint rebuilds the tree. `stats.manifest_hashed_files` counts manifest entries hashed to verify a loaded checkpoint and compute the new project digest, not file contents. An edge change still requires hashing all edges separately.

Files whose parsed structures and bindings match need only hash and stamp updates. A body-only edit still reports impact and advances the source revision, but skips relinking and rewriting those structures. Pending graph work still runs.

`python scripts/bench/native_project_resident.py PREVIOUS_EXE NEW_EXE` starts both watchers from copies of the same v2, v3 or v4 seed. It separates startup, the first edit and first projection from warm saves, compares indexing and save-to-reply times, memory, manifest entries hashed, fact writes, source checkpoint bytes, WAL growth and frame count, and independently verifies each version's digest, graph, active evidence and impact at every step. Legacy manifest and fact counts are inferred from the old algorithm. A reader prevents WAL reuse. On Windows the benchmark reports watcher write transfers (including stdout) and final checkpoint writes separately. Neither OS transfer counts nor WAL growth measure device-level writes.

### Lifecycle Wiki

Use a dedicated `--wiki-root` per database. `lifecycle rebuild` creates or replaces `index.md` from the current visible graph, without rereading original sources. It starts generation tracking on first use, archives a legacy index and generated source/entity pages in `.lifecycle-history`, and leaves unmarked pages alone. The snapshot records the resolved database path hash and generation. The command checks the generation again before replacing the index. This is not the legacy multi-page `wiki rebuild` workflow.

`apply --wiki-root` publishes **after** the graph commit. If publication fails it exits 1 with `graph_committed: true`, `wiki_dirty: true` and `wiki_error` on stdout. Query the graph and retry **only** `lifecycle rebuild`. On success, `wiki` describes the published generation; the outer fields describe the original graph commit. A compatible wheel (`LIFECYCLE_WIKI_FORMAT = 1`) shares the Rust renderer; the full app still owns publication and uses Python rendering with older or absent wheels.

Run `python scripts/smoke_native.py NATIVE` for parity. Use `python scripts/bench/native_cli.py PACKAGED NATIVE` for reads, `scripts/bench/native_write.py` for writes or `scripts/bench/native_wiki.py` for publication with the same arguments. The Wiki comparison checks snapshot bytes and separates fresh-process times from in-process rebuilds. `python scripts/bench/native_migration.py PACKAGED NATIVE` compares backup, migration and reopening on disposable copies, checking integrity, stored rows, graph schema and search.

## Installation Methods

**Note**: The Rust core is currently a **separate optional extension** that must be installed independently from the main `mnemosyne-kg` package. It is not automatically built during the main package installation.

### Method 1: Install from GitHub Releases (Recommended)

Pre-built wheels are available on GitHub Releases for common platforms:

```bash
# Download platform-specific wheel from GitHub Releases
# https://github.com/tipsy-kereru/mnemosyne/releases

pip install mnemosyne_core-*.whl
```

Supported platforms:
- `linux-x86_64` (manylinux2014)
- `darwin-arm64` (macOS Apple Silicon)
- `darwin-x86_64` (macOS Intel, best-effort)

### Method 2: Build from Source

For contributors or unsupported platforms:

```bash
# Clone repository
git clone https://github.com/tipsy-kereru/mnemosyne.git
cd mnemosyne/mnemosyne-core

# Install Rust toolchain (one-time setup)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env

# Install maturin
pip install maturin

# Build and install
maturin develop --release  # For development
# OR
maturin build --release && pip install target/wheels/mnemosyne_core-*.whl  # For wheel
```

### Method 2: Pre-built Wheels

Pre-built wheels are available on GitHub Releases for common platforms:

```bash
# Download platform-specific wheel from GitHub Releases
# https://github.com/tipsy-kereru/mnemosyne/releases

pip install mnemosyne_core-*.whl
```

Supported platforms:
- `linux-x86_64` (manylinux2014)
- `darwin-arm64` (macOS Apple Silicon)
- `darwin-x86_64` (macOS Intel, best-effort)

### Method 3: Build from Source

For contributors or unsupported platforms:

```bash
# Clone repository
git clone https://github.com/tipsy-kereru/mnemosyne.git
cd mnemosyne/mnemosyne-core

# Build release wheel
maturin build --release

# Install locally
pip install target/wheels/mnemosyne_core-*.whl
```

## Requirements

### System Requirements

- **Rust**: 1.70+ (via rustup or system package manager)
- **Python**: 3.11+ (3.13 recommended)
- **maturin**: 0.15+ (for building from source)

### Platform Support

| Platform | Status | Notes |
|----------|--------|-------|
| Linux x86_64 | ✅ Full | Pre-built wheels available |
| Linux aarch64 | ⚠️ Best-effort | Build from source |
| macOS ARM64 | ✅ Full | Pre-built wheels available |
| macOS x86_64 | ⚠️ Best-effort | Build from source |
| Windows x86_64 | Supported | CPython 3.11 core bundled in the release EXE |

## Verification

Test that the Rust core is working:

```python
# test_rust_core.py
import mnemosyne_core

# Test Wiki module
markdown_files = mnemosyne_core.glob_markdown(".", False)
print(f"Found {len(markdown_files)} markdown files")

# Test Graph module
query = mnemosyne_core.EntityQuery(limit=10)
print(f"Query created: {query}")

# Test Database module
print("Rust core modules loaded successfully!")
```

Run tests:
```bash
pip install pytest
pytest tests/test_rust_core_*.py -v
```

## Module APIs

### Wiki Module

```python
import mnemosyne_core

# Find markdown files
root = "/path/to/wiki"
entities = sorted(mnemosyne_core.glob_markdown(root + "/entities", True))
sources = sorted(mnemosyne_core.glob_markdown(root + "/sources", True))
options = mnemosyne_core.IndexOptions("2026-01-01T00:00:00Z", ["## Editing guidance"], False)
index_text = mnemosyne_core.rebuild_index(root, entities, sources, options)
```

### Graph Module

Evidence, experience and project views use the provider's current grants, not a caller-supplied
`scope_id`. In the trusted local API below, a scope filter applies to both endpoints and every
edge before traversal or counting. Omitting it selects the local graph across scopes. A missing
endpoint raises `ValueError`; disconnected visible endpoints return `None`.

```python
import mnemosyne_core

# Query entities
query = mnemosyne_core.EntityQuery(
    search_term="authenticate",
    entity_type="function",
    scope_id="project-x",
    limit=100
)
results = mnemosyne_core.query_entities("/path/to/graph.db", query)

# Query relations
rel_query = mnemosyne_core.RelationQuery(
    source="e1",
    relation="calls",
    scope_id="project-x",
    limit=100
)
relations = mnemosyne_core.query_relations("/path/to/graph.db", rel_query)

# Find shortest path
path = mnemosyne_core.find_path("/path/to/graph.db", "EntityA", "EntityB", scope_id="project-x")
if path is not None:
    print(f"Path length: {path.length}")

# Get statistics
stats = mnemosyne_core.get_stats("/path/to/graph.db", scope_id="project-x")
print(f"Entities: {stats.entity_count}, Relations: {stats.relation_count}")
```

### Database Module

```python
import mnemosyne_core

# Execute raw SQL query
result = mnemosyne_core.execute_query(
    "/path/to/db.db",
    "SELECT * FROM entities WHERE type = ?",
    ["function"]
)
print(f"Found {result.row_count} rows")

# Batch insert entities
entities = [
    mnemosyne_core.EntityInsert(
        id="e1",
        entity_type="function",
        name="authenticateUser",
        properties="{}",
        created_at="2024-01-01T00:00:00Z",
        updated_at="2024-01-01T00:00:00Z",
        version=1,
        source_channel="rust"
    )
]
batch_result = mnemosyne_core.batch_insert_entities("/path/to/db.db", entities)
print(f"Inserted: {batch_result.inserted}")

# Batch update entities (with skip-unchanged optimization)
updates = [
    mnemosyne_core.EntityUpdate(
        id="e1",
        entity_type="function",
        name="authenticateUser",
        properties='{"verified": true}',
        updated_at="2024-01-02T00:00:00Z",
        content_hash="new-hash"
    )
]
# If content_hash matches stored value, update is skipped
batch_result = mnemosyne_core.batch_update_entities(
    "/path/to/db.db",
    updates,
    skip_unchanged=True
)
```

## Troubleshooting

### Rust compiler not found

**Error**: `cargo: command not found`

**Solution**: Install Rust toolchain:
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

### Build fails on macOS

**Error**: `ld: library not found for -lssl`

**Solution**: Install OpenSSL via Homebrew:
```bash
brew install openssl
export OPENSSL_DIR=$(brew --prefix openssl)
```

### Python version incompatibility

**Error**: `Python 3.10 is not supported`

**Solution**: Upgrade to Python 3.11+:
```bash
# macOS
brew install python@3.13

# Linux
sudo apt install python3.13  # Ubuntu/Debian
sudo dnf install python3.13  # Fedora
```

### maturin not found

**Error**: `maturin: command not found`

**Solution**: Install maturin:
```bash
pip install maturin
```

## Development

### Building for release

```bash
cd mnemosyne-core
maturin build --release --strip
```

### Building for debug

```bash
cd mnemosyne-core
maturin build
```

### Running tests

```bash
# Rust unit tests
cargo test --lib

# Python integration tests
pytest tests/test_rust_core_*.py -v
```

### Adding new functions

1. Add function to appropriate module (`src/wiki.rs`, `src/graph.rs`, or `src/db.rs`)
2. Mark with `#[pyfunction]`
3. Add to `src/lib.rs` module exports
4. Add Python bindings in `src/lib.rs`
5. Build and test

## Performance Benchmarks

Based on test suite results (45 tests, 0.06s total):

| Operation | Python | Rust | Speedup |
|-----------|--------|------|---------|
| Wiki rebuild (500 files) | 5s | 1-2s | 2.5-5x |
| Graph query (10k entities) | 500ms | 100-200ms | 2.5-5x |
| Batch insert (100 entities) | 30ms | 10ms | 3x |
| FTS5 search | Variable | 2-3x faster | BM25 in C |

## Architecture

```
mnemosyne-core/
├── src/
│   ├── lib.rs          # Python module definition
│   ├── wiki.rs         # Wiki operations (glob, index, write)
│   ├── graph.rs        # Graph queries (search, path, stats)
│   ├── db.rs           # Database operations (query, batch)
│   └── types.rs        # Shared types (EntityQuery, BatchResult, etc.)
├── Cargo.toml          # Rust dependencies
└── tests/              # Rust unit tests
```

**Dependencies**:
- `pyo3`: Python bindings
- `rusqlite`: SQLite interface
- `petgraph`: Graph algorithms
- `rayon`: Parallel processing
- `serde`: Serialization
- `chrono`: Date/time handling

## Contributing

When contributing to the Rust core:

1. Follow Rust best practices (`cargo clippy -- -D warnings`)
2. Add tests for new functions
3. Update this documentation
4. Run full test suite before submitting
5. Ensure Python bindings are properly typed

## License

Same as main Mnemosyne project (MIT/Apache-2.0 hybrid - see LICENSE file).

## Related Documentation

- [Main README](../README.md)
- [Binary Install Guide](BINARY_INSTALL.md)
- [Architecture](ARCHITECTURE.md)
- [Python Manual](MANUAL.md)
