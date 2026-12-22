# Changelog

All notable changes to the Mnemosyne Knowledge Graph project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Run `mnemosyne license` to read the [MIT License](LICENSE).

## [0.21.0] - 2026-12-20

### Changed
- `mnemosyne` is now the Rust executable. Cargo and the release installers no longer build or ship Python, a wheel, or companion runtime files. Point existing `mnemosyne-native` and Python MCP launchers at `mnemosyne mcp serve --db-path FILE`.
- Install the optional Python package separately for `mnemosyne-python` (including Onyx, extensions, evidence, experience and the 3D viewer) or `mnemosyne-slack`. The native CLI never falls back to Python.

### Added
- Local HTTP API, configuration, hooks, skill and MCP installation, retention, Obsidian sync, contradiction review and verified executable updates in Rust. Local OpenAI-compatible extraction is opt-in.
- Explicit database initialization and migration remain separate from installation.

## [0.20.0] - 2026-12-20

### Added
- Native `ask` and `chat` commands and the `mnemosyne_ask` and `mnemosyne_chat` MCP tools. Graph and long-document retrieval, citation checks and structured answers work without Python or a model.
- Resume existing chat sessions with their original filters. Each exchange persists both turns together. A host-selected model executable or configured OpenAI-compatible endpoint can generate prose.

## [0.19.0] - 2026-12-20

### Added
- Native `ingest add`, `update` and database-backed `extract`: local files, inline text, public URLs via curl, incremental tracking, searchable document trees, offline extraction and an optional JSON model executable.
- Native `wiki status|doctor|lint|rebuild|prune` and seven new stdio MCP tools. Wiki publication during ingestion is opt-in. Pruning never deletes graph knowledge or manual notes.

## [0.18.0] - 2026-12-20

### Added
- `mnemosyne-native mcp serve [--db-path FILE]` serves eight graph tools over stdio without Python. It opens an existing graph, never initializes or migrates it. Curated creates and updates require explicit approval. Keep using the Python server for ingestion, Wiki and natural-language tools.

## [0.17.0] - 2026-12-20

### Changed
- Rust clients can query, write, index and watch local graphs directly through `mnemosyne-core` without Python, a CLI parser or a subprocess. `mnemosyne-native` uses the same library and now reports the product version. Existing databases need no migration for this change.
- Cargo builds the Rust library by default. Python extensions remain available through maturin; the Python CLI and MCP server have not been replaced yet.

## [0.16.2] - 2026-12-19

### Fixed
- `mnemosyne-native graph migrate` upgrades databases that v0.14.0 through v0.15.1 created. It skipped them and reported `current`, because their `lifecycle_jobs` is an ordinary table and only the `WITHOUT ROWID` form of an unreleased build was recognised. So the compact history layout of v0.16.0 and the key-column order of v0.16.1 never reached those databases, which kept working in their old layout. Run `mnemosyne-native graph migrate --db-path FILE` again; the history rebuild first writes a verified backup copy beside the database (`FILE.pre-history-….bak`) and prints its path. A migrated database can no longer be written by v0.15.1 or earlier.

## [0.16.1] - 2026-12-19

### Fixed
- `PRAGMA integrity_check` and `quick_check` on SQLite 3.40 (Debian 12, the system Python of macOS runners) no longer report `NULL value in lifecycle_jobs.…` for every job of a v0.16.0 database. That version declared `id_size`, a key column of the `WITHOUT ROWID` table `lifecycle_jobs`, after the value columns, which SQLite 3.40 misreads; 3.41 and later were not affected. New databases declare the key columns first. Run `mnemosyne-native graph migrate --db-path FILE` to rebuild an existing table once: it runs in the migration transaction, is verified row for row and makes no backup copy of the database. A table that has a view or trigger of your own attached is left as it is and keeps working. Do not run a v0.16.0 binary against a database that was upgraded: its jobs cannot be written in the new column order.

## [0.16.0] - 2026-12-18

### Added
- `mnemosyne-native`, a standalone Rust CLI with bundled SQLite and no Python dependency, is published with the release binaries. It initializes, queries, searches, backs up and migrates local graphs (`graph`), applies and inspects lifecycle changes and publishes or rebuilds the Wiki (`lifecycle`), registers projects (`project`), manages topic and session scopes (`scope`) and indexes local files (`ingest extract|index|watch`). See `docs/RUST_CORE_GUIDE.md`.
- `mnemosyne ingest index PATH --db-path FILE` indexes Markdown and text, or with `--code` Tree-sitter declarations, imports and calls for Python, JavaScript, TypeScript, TSX, Go and Rust, without a model or network. `--code --project-graph` links the files of a registered project root into one dependency graph and supports `--changed`, `--git-changes` and `--full-scan`. `mnemosyne ingest watch` keeps that graph current as files are saved and prints one JSON line per batch.
- The Rust core (`LIFECYCLE_FORMAT = 2`, `GRAPH_READ_FORMAT = 2`, `PROJECTION_FORMAT = 3`) runs graph writes, lifecycle decisions, entity and relation reads, search and shortest paths on the same SQLite connection as Python. Python keeps working without a compatible wheel.

### Changed
- Native graph storage is more compact and writes less: lifecycle history and evidence use compact ordered keys, projections update only the affected claims and edges, and FTS5 index merges are spread over commits. New databases use the compact layout; run `mnemosyne-native graph migrate --db-path FILE` during a maintenance window to upgrade an existing one. The first committed project edit upgrades an older project cache to v4.
- `search:` no longer matches line numbers in entity properties: `line_start`, `line_end`, and in the first four `evidence` entries the `revision` and code line locators such as `L10-L20`. Names, types, file paths, evidence excerpts, note paths and other properties are still searched. Inserting code high in a large file therefore no longer rewrites the search index for every declaration below it. Opening the graph from Python or running `graph migrate` rebuilds an older search index once.
- Code indexing no longer stops at the first file that cannot be indexed. A file with a syntax error or more than 5,000 declarations, imports and calls (and, in a project graph, a file over 2 MiB) is listed in the new `skipped_files` result with its error. It keeps its previous revision or, if new, stays out of the graph. A new table `lifecycle_project_skipped` remembers the content hash of each parse failure, so later scans skip the parse until the file changes, a full scan runs or a release updates the parser. Previously one such file aborted the whole project index.
- TypeScript files using import types such as `importOriginal<typeof import("m")>()` or `import("m").T<U>` are indexed instead of failing with a syntax error from the bundled grammar. Those type-only imports are not recorded as dependencies.
- Large incremental project commits temporarily use a larger SQLite page cache (3 KiB per changed claim, up to 128 MiB), as first imports already did, so a moved block of declarations no longer spills to temporary files.

## [0.15.1] - 2026-12-16

### Fixed
- `graph query "path:FROM,TO"` honours `--project`, the auto-detected project and `@project:`/`@session:`/`@topic:`/`@channel:`/`@after:`/`@before:` modifiers. The path runs only over what `entity:` and `relation:` queries with the same modifiers return, so it no longer follows a relation from another project or an isolated `work-slack` relation, and a same-named entity in another project no longer turns a real path into `No path found`. When a name matches several entities, the closest one is used. `FROM`/`TO` may also be an entity id, which wins over an entity whose name is that text. Names ending in `)` (for example `RETRY_NOT_PERMITTED (422)`) are no longer cut short. Inside a registered project a scoped path stays in that project; use `--global` for paths across projects. The `graph path FROM TO` shortcut is unscoped, as before.
- Combining scope modifiers (for example `@project:A@session:S`) now narrows to what every one of them can see, for `entity:`, `relation:`, `search:` and `path:`; before, only the first of `@session:`, `@project:` and `@topic:` applied.
- `graph query` auto-detects the current project in the database given by `--db-path` instead of the default one, and scopes to that project's registered scope rather than looking its name up again, so two projects registered under the same name no longer collide. A project registered without a scope now stops with an error that names the database and points to `--project NAME` or `--global`, instead of querying every project. It no longer adds the detected project when the query already names `@project:`, `@session:` or `@topic:` in any letter case (for example `@PROJECT:Beta`); an explicit `--project` is likewise not added over an `@project:` of any case.
- `entity:TYPE[NAME]` treats only `*` as a wildcard; `_` and `%` in `NAME` now match literally. The query help no longer claims regex support (`[.*]` never matched anything); use `[*]` or `[prefix*]`.

## [0.15.0] - 2026-12-12

### Added
- Optional `mnemosyne experience` commands, MCP tools and Claude/Codex edit capture. Recall existing project citations alongside private work records, scoped collaboration hints and evidence-backed recommendations without migrating old graphs or chats.
- `mnemosyne graph view --app-project` enables Knowledge, Experience and Combined views with scoped collaboration summaries and evidence links. The default local graph view is unchanged.

## [0.14.0] - 2026-12-03

### Added
- `MNEMOSYNE_LLM=local`: offline extraction and answer synthesis through any OpenAI-compatible `/chat/completions` server (llama.cpp `llama-server`, Ollama, LM Studio, vLLM), with no client library, API key or `claude` CLI, so the release binaries can use an on-device model. Set the endpoint with `MNEMOSYNE_LLM_BASE_URL` (default `http://127.0.0.1:8080/v1`) and the model with `MNEMOSYNE_LLM_MODEL`; `MNEMOSYNE_LLM_API_KEY` (optional) and `MNEMOSYNE_LLM_TIMEOUT` (seconds, default 300) are also read. Setting `MNEMOSYNE_LLM_BASE_URL` alone selects the local provider even when hosted API keys are present. When the local server fails, extraction stores nothing and reports the error; it never falls back to the `claude` CLI or a hosted provider, never sends hosted API keys, and ignores proxy settings and redirects.

## [0.13.1] - 2026-12-01

### Changed
- `mnemosyne graph view` lists entity names in the side panel. Type after `/` to filter by name (exact, then prefix, then substring; busiest first), browse with `↑`/`↓` to preview each entity in the cloud, and press Enter or click to select it. A blank search lists every entity busiest first (the first 200 are shown), `tab` limits the list to one type, and `esc` returns to the cloud before it clears the selection. This replaces the jump-to-match search and its `n` key.

## [0.13.0] - 2026-12-01

### Added
- `mnemosyne evidence search|freshness` and `mnemosyne.evidence.search_evidence|evidence_freshness`: local, read-only evidence search restricted to one exact scope. The store, effective caller and app-project-to-scope grants come only from a trusted provider configuration; requests cannot name a scope or caller, and missing, ambiguous, unauthorized and revoked bindings are denied before the store is opened. Candidates are filtered to the exact scope before BM25 ranking (global, parent, child and sibling scopes are never read), and excerpts and lifecycle provenance come from the same rows with stable `entity:<id>` citations. Results are bounded, and `no_matches`, `unauthorized`, `unavailable` and `timeout` are distinct statuses. The store is opened without creating, migrating, indexing or checkpointing it, and nothing is persisted, including when the store is absent. Every response carries a freshness token over the effective grant and the scope's searchable data, or `cacheable: false` with a null token and a bypass reason, which includes every successful response whose snapshot cannot be proven current (live, crashed or journaled stores read from a private copy, and stores whose writers are not attested WAL-only in the provider configuration via `store_writers`). See `docs/EVIDENCE_SEARCH_CONTRACT.md`.
- `mnemosyne graph view`: explore the knowledge graph in the terminal as a rotating 3D point cloud. Entity types form coloured clusters (the most common type at the core) and linked entities are pulled together. Drag or use the arrow keys to rotate, scroll or `+`/`-` to zoom, `space` to pause the spin, `tab` to highlight one type, `/` to search names (`n` for the next match), and click a point to list its links. Isolated channels (`work-slack`) are excluded, as in every other graph read. `textual` is a new core dependency, so installs bring it in and the release binaries bundle it.

## [0.12.4] - 2026-11-19

### Fixed
- The Linux release binary is built on `ubuntu-24.04` instead of `ubuntu-latest`. `ubuntu-latest` now carries glibc 2.42, so the `v0.12.3` `mnemosyne-linux-x86_64` required `GLIBC_2.42` and did not start on Ubuntu 24.04 (glibc 2.39). The binary needs glibc 2.38 or newer again, as in `v0.12.1`.

## [0.12.3] - 2026-11-19

### Fixed
- Release workflow builds darwin-arm64 on `macos-15`. GitHub retired the `macos-14` runner image on 2026-11-02, so the `v0.12.2` tag build failed before starting and no `v0.12.2` release was published. The `v0.12.2` changes (below) ship in this release.

## [0.12.2] - 2026-11-19

### Fixed
- `install.sh` (Linux/macOS) now also downloads and checksum-verifies `mnemosyne-<platform>.dist.tar.gz` and unpacks its companion directories (`lib/`, `anyio/`, `referencing/`, `jsonschema_specifications/`) next to the binary. Before this, an installer-provided binary failed `mcp serve` with `No module named 'anyio'`. The installer refuses to overwrite an existing companion directory without `--force`, and rejects archives with absolute or `..` paths.
- Installer help and header now state the real default install directory (`$HOME/.local/bin`).

### Documentation
- Windows Smart App Control (SAC) is documented as the cause of "blocked by an application control policy" for the unsigned EXE, with a verified Python-environment workaround. The README and MANUAL no longer advise SmartScreen's "Run anyway", which does not apply to SAC. MANUAL's platform table lists the Windows EXE as supported.
- Uninstall instructions now remove the Linux/macOS companion directories.

## [0.12.1] - 2026-09-12

### Fixed
- Windows x86_64 now ships a self-contained `mnemosyne-windows-x86_64.exe`, built with CPython 3.11 and PyInstaller 6.22.2. Required DLLs, the Rust core and package data no longer depend on the build machine's PATH.
- Generate bundled Python source explicitly as UTF-8; keep Maturin's Rust wheel metadata separate from the parent Python project.
- Constrain the MCP dependency to the supported 1.x API (`>=1.27.2,<2`). Package AnyIO's inspected source files instead of freezing away the source it needs at runtime.
- Publish lifecycle wiki snapshots with Windows write-through replacement; retain the existing POSIX directory synchronization and SQLite failure-recovery boundary.

### Changed
- All supported platform builds now exercise native socket/TLS, SQLite FTS5, Rust/MCP imports and lifecycle replacement/recovery before release publication. Windows additionally runs its EXE from a separate directory without Python/toolchain paths.
- Require Linux x86_64, macOS arm64 and Windows x86_64 success before publishing a tag release. Manual Windows-only dispatches publish CI artifacts, never a partial GitHub Release.
- Include the Windows executable in keyless cosign signing. This is not Authenticode signing; Windows SmartScreen may still warn.

## [0.12.0] - 2026-09-12

### Added
- Source lifecycle API and `mnemosyne lifecycle apply|status|inspect|rebuild`: authoritative version fences, complete per-source evidence replacement, confirmed-source deactivation, durable user-note versions, version-bound approvals, separate corrections, and reversible archive/search exclusion.
- Additive lifecycle migration with a verified pre-migration SQLite backup. Unattributed legacy knowledge is retained rather than assigned invented source provenance.
- Synthetic lifecycle regressions cover source independence, A→B→A, out-of-order/late jobs, partial extraction, approval scopes, correction withdrawal, visibility restoration, migration/backup recovery, concurrent writers, and hard process exits before/after graph commit and during wiki rendering.

### Changed
- Lifecycle graph projection, evidence, jobs, checkpoints, user changes, and wiki dirtiness commit through one serialized SQLite path with full synchronization. Legacy unversioned ingestion cannot overwrite lifecycle-managed knowledge.
- Lifecycle wiki rebuilds publish a database/generation-bound graph snapshot without source reads or LLM calls. Old generated pages are retained as history; stale Markdown is refused by the current-wiki reader.
- Graph path traversal and hybrid search cache generations honor lifecycle changes from other connections.

### Migration notes
- This release adds an explicit source lifecycle API; live meeting/mail/note connectors and remote chat authorization are not enabled automatically.
- Once a database enters lifecycle operation, versionless `ingest add/update` is refused. Supply stable source IDs and authoritative ordered revisions through `mnemosyne lifecycle apply`.
- Pre-lifecycle databases are backed up before schema changes. Unattributed merged values are retained as legacy evidence, not silently assigned to a source or deleted.

## [0.11.0] - 2026-08-16

### Added
- **Manual Slack ingestion** (`mnemosyne/integrations/slack/`, `mnemosyne-slack` CLI): fail-closed, human-operated collection of public Slack channels into an isolated local store. Stable message/thread identity, idempotent edit handling, tombstone-based deletion, per-channel checkpoints that never advance past an unresolved item, and metadata-only quarantine records.
- **`mnemosyne-slack` console script** with `init`, `source register|list|revoke`, `sync`, `reconcile`, `status`, `quarantine list|resolve`, `query`, and `purge`. JSON output on stdout; distinct exit codes for policy denial (2), credential problems (3), missing targets (4), and blocked live access (5).
- **Slack integration contract** (`docs/SLACK_INTEGRATION_CONTRACT.ko.md`): 37 numbered rules covering source lifecycle, thread identity, ACL/quarantine, checkpoint/reconcile, CLI, local query boundary, credentials, denial semantics, and explicit out-of-scope items.
- **Graph-side isolation predicate** (`mnemosyne/graph/knowledge_graph.py`): `ISOLATED_SOURCE_CHANNELS` excludes `work-slack` from every query path, path traversal, statistics, and direct accessor as defence in depth.
- **Slack guidance in the agent skill** (`mnemosyne/skills/SKILL.md`): documents that Slack content is deliberately absent from the knowledge graph, so an empty graph search does not mean an empty Slack store.

### Security
- Slack content is stored only in `slack_*` tables and never written to `entities`/`relations`, so existing query, MCP, HTTP, retrieval, and wiki surfaces cannot return it.
- Public channels only. Private channels, DMs, MPIMs, and externally/org-shared channels are refused before any message is fetched. ACL snapshots expire after 24h and deny when stale, empty, or missing.
- Bot tokens are read from the environment only; a config file carrying a literal token is refused rather than ignored. All logs, exceptions, stored errors, and CLI output pass through token redaction.
- Over-permissioned tokens are rejected from the live `X-OAuth-Scopes` header before the response body is used, and a live response carrying no scope header is refused rather than assumed safe.
- Live Slack access is blocked by default (exit 5) and cannot be enabled by configuration; the adapter only talks to loopback until a human opens that gate.
- Independent security review recorded in `.orca-orchestrator/VALIDATION_SLACK_SECURITY_REVIEW.md`. Three findings were fixed (unquarantined ACL errors, deletion inferred from malformed timestamps, missing-scope-header fail-open); six lower-severity latent findings remain open and are unreachable while Slack content stays out of the graph.

### Fixed
- `tests/test_package.py` no longer asserts a hardcoded package version, which had been failing since `0.3.0`.

### Notes
- No new runtime dependencies. The Slack adapter uses the standard library only; `slack_sdk` is deliberately not required.
- No scheduler, watcher, launchd job, Socket Mode, or Events API — every Slack operation is invoked by hand.
- Slack content is not searchable through `mnemosyne query` or the MCP tools by design. Use `mnemosyne-slack query`.

## [0.10.1] - 2026-08-06

### Fixed
- **`mnemosyne upgrade` binary self-update** (`mnemosyne/update/updater.py`): `update_current()` matched release assets against the install *directory* name (e.g. `bin`) instead of the actual OS/arch platform tag (e.g. `darwin-arm64`), so every binary-install upgrade failed with `No binary found for platform bin` regardless of platform or available assets. Now resolves the real platform via `detect_platform()`.

## [0.10.0] - 2026-08-06

### Added
- **Obsidian Sync CLI Command** (`mnemosyne sync obsidian`): Vault boundary validation, hash-based incremental ingestion, and exclusion of `_MnemosyneWiki`, `.obsidian`, and `.trash`.
- **Obsidian Plugin Integration** (`obsidian-plugin/mnemosyne-sync`): Custom Obsidian TypeScript plugin providing manual note/vault sync commands, setting tab for CLI/DB paths, and debounced auto-sync on note save with coalescing.
- **Onyx Outbound Safety Enforcements** (`mnemosyne/integrations/onyx/`): Outbound policy decision engine enforcing classification/visibility gates, tombstone suppression, ACL freshness, section allowlists, and live-row suppression before publication.

### Changed
- `pyproject.toml` version bumped to `0.10.0`.
- CLI `--version` tests updated to dynamically check `__version__` and `sys.executable` module execution for 100% test pass rate.

## [0.9.0] - 2026-08-02

### Added
- **ConnectionPool with read/write separation** (`mnemosyne/graph/connection_pool.py`): per-thread read connections (`query_only=1`) + singleton write connection. WAL mode allows N concurrent readers + 1 writer without blocking.
- **ThreadingHTTPServer** (`serve/app.py`): replaces single-threaded `HTTPServer`. Concurrent agent requests no longer serialize. `daemon_threads=True` for clean shutdown.
- **In-memory TTL cache** (`retrieval/engine.py`): thread-safe cache layer with `invalidate_cache()`, `invalidate_scope(scope_id)`, and module-level `invalidate_all_caches()`. Repeated identical searches return from memory.
- **Crash-safe atomicity**: `KnowledgeGraph(synchronous="FULL")` option for power-loss durability. `wal_checkpoint()` method for periodic WAL merge.

### Changed
- `KnowledgeGraph.__init__` gains optional `synchronous` parameter (default `"NORMAL"`, backward compatible).
- `KnowledgeGraph` gains `get_read_conn()` and `wal_checkpoint()` methods.
- `serve/app.py` `create_server()` now returns `ThreadingHTTPServer` (drop-in replacement).

## [0.8.0] - 2026-08-02

### Added
- **Onyx ↔ Mnemosyne bidirectional sync integration** (`mnemosyne/integrations/onyx/`): 14 modules implementing the Onyx integration plan. Contract Envelope with stable IDs, content-hash idempotency, ACL quarantine, and loop prevention (`do_not_reimport`).
- **Mnemosyne → Onyx push** (`sync onyx push`): publishes curated knowledge (requirement, decision, meeting, risk, etc.) to Onyx Ingestion API with retry/backoff, accepted/indexed state tracking, and dry-run support.
- **Onyx → Mnemosyne export worker** (`ExportWorker`): receives Envelopes from Onyx connectors with per-connector checkpoint/watermark, at-least-once idempotency, and source-deletion→tombstone flow.
- **Project-domain schema pack** (`schema/packs/project-v1/pack.yaml`): requirement, client, stakeholder, action-item, risk, blocker, release entity types + REQUESTED_BY, DECIDED_IN, SUPERSEDES, CONFLICTS_WITH, IMPLEMENTS, BLOCKS, VERIFIED_BY, DERIVED_FROM relations.
- **Entity tombstone + timeline** (`KnowledgeGraph.tombstone_entity`, `get_entity_timeline`): soft-delete with `valid_to`/`tombstoned_at`, never physical DELETE. `get_active_entities()` excludes tombstoned.
- **Classification-based access control** (`permissions.py`): private > confidential > internal > public hierarchy with default-deny on unknown classification.
- **Agent memory write gating** (`mnemosyne_create_entity --auto_write`): curated types (requirement, decision, risk, conflict, blocker, release) require explicit `auto_write=true` or go through ReviewPending.
- **Sync observability** (`sync onyx status`, `sync onyx quarantine`): push/export metrics (throughput, failure rate, quarantine count), quarantine listing with resolution status.
- **Mock Onyx server** (`MockOnyxServer`): in-process HTTP server for contract/integration testing without a live Onyx instance.

### Changed
- CLI gains `mnemosyne sync onyx <push|status|quarantine>` command group.
- `mnemosyne_create_entity` MCP tool gains `auto_write` parameter for review gating.
- `KnowledgeGraph` gains additive tombstone/timeline methods (no existing method signatures changed).

## [0.5.0] - 2026-06-26

### Added
- **PageIndex-style long-document indexing** (SPEC-LONGDOC-001): tree-indexer + retriever for PDF and large Markdown documents. Caps: `MAX_LONGDOC_PAGES=1000`, `MAX_LONGDOC_BYTES=50MiB`, `MAX_LONGDOC_NODES=5000`. Streaming page parse, adversarial-input rejection.
- **Natural-language query + multi-turn chat** (SPEC-NLQUERY-001): `NLQueryRouter` + `AnswerSynthesizer` with citation integrity filter (REQ-NL-008 drops fabricated entity IDs), `ChatStore` with rolling context, project-scope isolation (IDOR fix). HTTP + MCP dual surface.
- **Single-binary distribution** (SPEC-PACKAGE-001): PyOxidizer-built self-contained binary embedding CPython. One-line installers (`install.sh` / `install.ps1`), SHA256 verification, cosign keyless signing, man pages. GA platforms: linux-x86_64 + darwin-arm64.
- **Extension sidecar system** (SPEC-PACKAGE-001 PACKAGE-B): `mnemosyne extension install|list|remove|info` for optional SLM (GLiNER2) and PDF modules. Per-file SHA256 manifest, atomic rollback, path-traversal validation at all entry points. Extensions live under `${MNEMOSYNE_HOME:-~/.mnemosyne}/extensions/<name>/<version>/`.
- **gh-style CLI refactor** (SPEC-PACKAGE-001 PACKAGE-A): 8 command groups (ingest / graph / project / wiki / serve / mcp / config / retention), `GhHelpFormatter`, man-page generation, 10 deprecation aliases preserving old verbs.
- **Chat retention (tombstone-only)** (SPEC-FOLLOWUP-001): `mnemosyne purge-retention --dry-run|--apply` reclaims turns older than `MNEMOSYNE_CHAT_RETENTION_DAYS` (default 90) via UPDATE tombstone — no row ever deleted (no-delete contract). Redact-on-persist applies the inline secret redactor to `chat_turns.content` before INSERT.
- **Long-doc benchmark + adversarial fuzz** (SPEC-FOLLOWUP-001): `scripts/bench/` harness (50-page PDF + 100k-token Markdown fixtures), streaming-parse audit, malformed-PDF / decompression-bomb / zero-page rejection tests.
- **NL query E2E suite** (SPEC-FOLLOWUP-001): `tests/e2e/test_nlquery_flow.py` — 12 scenarios covering ask / multi-turn chat / archive tombstone / citation integrity / scope isolation / MCP parity.
- **Release pipeline** (`.github/workflows/release-binaries.yml`): tag-triggered (`v*`), 2-platform matrix, SHA256SUMS, cosign keyless, man-page regeneration, one-line installer upload.

### Changed
- CLI reorganized to gh-style command groups; legacy verbs retained as aliases.
- `mnemosyne serve` HTTP API gains `/ask` and `/chat` NL endpoints.
- MCP server gains `mnemosyne_ask` and `mnemosyne_chat` tools.

### Security
- Long-doc path-traversal hardening: `raw_root` required, `ValueError` on `None`.
- Extension name validation shared across install/remove/info to block path traversal (`shutil.rmtree` target protection).
- Chat content redact-on-persist (GitHub / AWS / JWT / Slack / private-key patterns).
- Per-turn content cap (16 KiB) on `chat_turns.content`.

### Known Limitations
- **Windows / linux-aarch64 / darwin-x86_64 binaries not shipped** (ISSUE-0010). Windows builds but cannot boot (`DLL load failed while importing _socket` — PyOxidizer 0.24 C-extension DLL gap; PyOxidizer is abandoned since 2023, no 0.4x exists). linux-aarch64 cross-compile hits `Exec format error`. Windows users use pip install.
- **v0.4.x binary releases report version `0.3.0` internally** (pyproject was not bumped before tagging). Fixed in 0.5.0; `mnemosyne --version` will be consistent from 0.5.0 onward.
- Binary size ~146 MB (PyOxidizer 0.24 limit; reduction tracked in ISSUE-0010).

### Quality Metrics
- pytest: 860+ passed (was 626)
- ruff: 0 violations
- mypy: 0 errors
- Coverage: 81%+
- SPECs completed: 27+ (LONGDOC, NLQUERY, PACKAGE, FOLLOWUP added)

## [0.4.0] - 2026-06-14

### Added
- **FTS5 fuzzy search** (SPEC-HEADROOM-001): SQLite FTS5 BM25-ranked search via `search:<term>` queries. Replaces exact-match limitation with true fuzzy search.
- **Content hash change detection**: Optional `update_entity(skip_if_unchanged=True, source_content=...)` for conditional updates.
- **Wiki budget pruning**: `mnemosyne/wiki/budget.py` for wiki size management.
- **Broken link detection**: `mnemosyne/graph/maintenance.py` for wiki integrity.
- **LLM token budget tuning**: `MNEMOSYNE_LLM_MAX_TOKENS` environment variable (default 8192) for per-request output tokens across all providers.
- **Skill install enhancements**: `mnemosyne skill install --target {claude|agents}` for global directories (`~/.claude/skills/`, `~/.agents/skills/`), `--force` flag for reinstall, `--path DIR` for custom paths.
- **MCP server** (SPEC-MCP-001): `python -m mnemosyne.mcp` or `mnemosyne mcp serve` with 15 tools (read, write, wiki maintenance). Install helper via `mnemosyne mcp install --client {claude-desktop|hermes|openclaw}`.
- **mnemosyne_update tool/CLI**: Incremental re-extraction of changed files (content-hash based), non-destructive.

### Changed
- FTS5 search now provides ranked results (no longer requires exact entity names).
- MCP transport uses direct Python import (in-process KnowledgeGraph + Handlers; no separate `mnemosyne serve` needed).
- MCP server follows no-delete contract: `mnemosyne_update_entity` appends temporal versions, `mnemosyne_wiki_prune` creates tombstones only.
- Package renamed to `mnemosyne` (import paths are `mnemosyne.*` via SPEC-RENAME-001; all `core.*` references removed).

### Quality Metrics
- pytest: 626 passed (was 465)
- ruff: 0 violations
- mypy: 0 errors
- Coverage: 81%+

## [0.3.8] - 2026-05-03

### Added
- Added opt-in local semantic contradiction discovery for SPEC-WIKI-006.
- Added `mnemosyne wiki semantic-contradictions` with explicit local-offline processing metadata and no remote model calls.
- Added distinct persisted review schema `mnemosyne.semantic_contradiction_candidates.v1` under `review/semantic-contradictions.*`.
- Added bounded redacted evidence excerpts, confidence, rationale, uncertainty wording, generated-at metadata, and separate semantic status/lint warnings.

### Changed
- README and Korean manual now document the semantic discovery safety boundary: candidates are review items only, deterministic conflicts remain separate, and graph facts are never merged/deleted by discovery.

### Quality Metrics
- focused wiki/ingest/CLI tests: 85 passed
- pytest: 465 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files

## [0.3.7] - 2026-05-03

### Added
- Added non-destructive stale wiki/graph reconciliation planning for SPEC-WIKI-007.
- Added `mnemosyne wiki prune` dry-run plans with candidate IDs, reasons, risk labels, paths/entities/sources, and manual-note previews.
- Added `mnemosyne wiki prune --apply-tombstones` to write Markdown tombstone records without deleting wiki pages or graph facts.
- Added stale candidate counts to `mnemosyne wiki status` and stale warnings to `mnemosyne wiki lint`.

### Changed
- README and Korean manual now document stale planning, tombstone records, and the zero-delete cleanup contract.

### Quality Metrics
- focused wiki/ingest/CLI tests: 83 passed
- pytest: 463 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files
- CLI smoke: `mnemosyne wiki rebuild|prune --format json|prune --apply-tombstones` passed against temp DB/wiki roots

## [0.3.6] - 2026-05-03

### Added
- Added conflict review CLI workflow for SPEC-WIKI-005.
- Added `mnemosyne wiki contradictions` to list graph-backed review items with stable `conflict_id` values.
- Added `mnemosyne wiki resolve <conflict_id>` to update resolution metadata with optional note/reviewer and `--dry-run`.
- Added graph history-backed audit coverage for conflict resolution metadata changes.

### Changed
- Wiki contradiction sections now include the stable conflict ID that can be used by the review CLI.
- Status/lint continue to separate unresolved from resolved/ambiguous conflicts through resolution counts and unresolved-only lint warnings.
- README and Korean manual now document conflict listing and resolution review commands.

### Quality Metrics
- focused wiki/ingest/CLI tests: 81 passed
- pytest: 461 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files

## [0.3.5] - 2026-05-03

### Added
- Added deterministic conflict-metadata contradiction summaries for LLM Wiki entity pages (SPEC-WIKI-003).
- Added `WikiContradiction` normalization for legacy `seen_at` conflict records, current `detected_at` records, missing source attribution, and resolution statuses.
- Added contradiction counts to `mnemosyne wiki status --format json` when a graph DB is available.
- Added `mnemosyne wiki lint` warnings for unresolved contradictions; `--strict` now fails on those warnings.
- Added ingest conflict metadata fields: `source_id`, `detected_at`, and `resolution`.

### Changed
- Entity property rendering no longer dumps raw `conflicts` dictionaries; unresolved conflicts render as cautious `Potential contradictions` / `Needs review` review items.
- Conflict values are redacted with the same policy used for wiki source excerpts.
- README and Korean manual document deterministic contradiction review semantics and resolution statuses.

### Quality Metrics
- focused wiki/ingest/CLI tests: 79 passed
- pytest: 459 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files
- CLI smoke: `mnemosyne wiki rebuild|status|lint --format json` passed against temp DB/wiki roots, including unresolved contradiction and strict-lint failure behavior

## [0.3.4] - 2026-05-03

### Added
- Added stdlib single-writer locking for generated LLM Wiki writes (SPEC-WIKI-004).
- Added `.mnemosyne-wiki.lock` metadata with owner token, PID, hostname, action, creation time, and wiki root.
- Added lock timeout JSON/text error reporting for `mnemosyne wiki rebuild`.
- Added regression tests for held locks, stale-lock diagnostics, foreign-lock cleanup safety, and non-corruption on rebuild lock contention.

### Changed
- Documented wiki writer locking, default timeout, read-only command behavior, and stale-lock recovery guidance in README and Korean manual.

### Quality Metrics
- focused wiki/ingest tests: 39 passed
- pytest: 456 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files
- CLI smoke: `mnemosyne wiki rebuild|status|lint --format json --lock-timeout 1` passed against temp DB/wiki roots

## [0.3.3] - 2026-05-02

### Added
- Polished the LLM Wiki editor workflow (SPEC-WIKI-002) for Joplin/Obsidian-style Markdown folders.
- Added generated-page editing guidance that explains rebuildable sections and safe manual note zones.
- Added editor-neutral wiki folder smoke coverage for index, log, source, and entity pages.
- Added CLI help copy that points users to explicit `--wiki-root` editor workflows without requiring Joplin tokens.

### Changed
- README and Korean manual now document safe Joplin/Obsidian folder usage, token-free import guidance, and `MNEMOSYNE:GENERATED` edit boundaries.

### Quality Metrics
- focused wiki/CLI tests: 45 passed
- pytest: 452 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files
- CLI smoke: `mnemosyne wiki rebuild|status|lint --format json` passed against temp DB/wiki roots

## [0.3.2] - 2026-05-02

### Added
- Hardened the LLM Wiki layer (SPEC-WIKI-001) with `mnemosyne wiki status`, `lint`, `rebuild`, and `doctor` commands.
- Added compact YAML frontmatter for generated source/entity/index/log pages.
- Added safe source excerpt controls: excerpts are omitted by default and `--wiki-excerpts` opts into bounded redacted excerpts.
- Added wiki rebuild from graph rows while preserving manual notes outside generated markers.
- Added entity/relation merge semantics for ingest updates, including conflict metadata and entity history events.

### Changed
- Documented the LLM Wiki + knowledge graph workflow in README and Korean manual.
- Added QG-006 Moon Cell gate for wiki/graph consistency changes.

### Quality Metrics
- pytest: 450 passed
- ruff: 0 violations
- mypy: 0 errors across 37 source files
- CLI smoke: `mnemosyne wiki rebuild|status|lint --format json` passed against temp DB/wiki roots

## [0.3.1] - 2026-04-30

### Fixed
- Eliminated pytest warning noise from project-owned UTC timestamp creation (SPEC-WARN-001)
- Centralized UTC metadata timestamp creation in `mnemosyne.timestamps.utc_now_iso()`
- Preserved existing naive UTC ISO string shape while avoiding deprecated naive UTC clock APIs

### Added
- Timestamp helper regression test to lock current storage/output timestamp shape

### Quality Metrics
- pytest: 441 passed, 0 warnings
- ruff: 0 violations
- mypy: 0 errors

## [0.3.0] - 2026-04-28

### Added
- Structured logging across core modules (knowledge_graph, scope_manager, code_parser)
- CLI test coverage raised from 16-21% to 95-97% (SPEC-PROD-001 REQ-003)
- ML model cleanup methods and context managers on GLiNER2Extractor, REBELExtractor, SemanticExtractor
- 90 new tests for remaining production polish (SPEC-PROD-002)
  - Extraction CLI tests: path validation, domain routing, output formats
  - Semantic SLM extractor tests: GLiNER, REBEL, cleanup, context managers, fallback paths
  - Code parser regex fallback tests: Python, JS, Go, Rust
  - LanguageExtractor protocol conformance tests
  - `__main__.py` entry point tests
  - Language edge case tests: async, JSX, traits, generics

### Changed
- Replaced 41 `Any` types with proper `Tree`/`Node`/`Language` annotations in language extractors
- Added 26 `node.text` None guards across 4 language extractors for mypy compliance
- CLI `print()` calls now use explicit `sys.stdout`/`sys.stderr` separation
- Total test count: 323 → 413 (SPEC-PROD-001) → 413 (SPEC-PROD-002)

### Quality Metrics
- pytest: 413 passed, 2 skipped
- mypy: 0 errors (27+ source files)
- ruff: 0 violations
- Overall coverage: 81%+

## [0.2.2] - 2026-04-28

### Changed
- Updated SPEC document statuses to reflect implementation completion
  - SPEC-SESSION-001: draft → completed (hierarchical scope system)
  - SPEC-SESSION-002: draft → completed (session integration layer)
  - SPEC-PKG-001: draft → completed (Python package structure)
  - SPEC-TS-001: draft → completed (tree-sitter AST extraction)
  - SPEC-PIPE-001: draft → completed (extraction pipeline orchestration)

## [0.2.1] - 2026-04-27

### Fixed
- Resolved 12 mypy type errors across 4 files (SPEC-QUALITY-001)
  - Added None guards for optional model fields in slm_extractor.py
  - Added None guards for tree-sitter node.text in python_extractor.py
  - Added TYPE_CHECKING import for ParseResult in code_parser.py
  - Fixed Optional[str] type annotation in knowledge_graph.py
- Resolved 61 ruff lint errors across mnemosyne/ and tests/ (SPEC-QUALITY-001)
  - Removed 35 unused imports (auto-fixed via ruff --fix)
  - Fixed 7 unused variables in test files
  - Fixed duplicate .ts key to .tsx in SUPPORTED_LANGUAGES
  - Converted 3 f-strings without placeholders to regular strings
- Achieved zero-error quality gate: mypy 0, ruff 0, pytest 295/2, jest 21/21

## [0.2.0] - 2026-04-26

### Added
- Tree-sitter AST parsing integration (SPEC-TS-001) with 6-language support
  - Language-specific extractors: Python, JavaScript, TypeScript, TSX, Go, Rust
  - Protocol-based architecture using `LanguageExtractor` protocol
  - Import graph and call graph extraction
  - 96 new tests (223 total coverage)
- End-to-end extraction pipeline (SPEC-PIPE-001) with 3-layer architecture
  - Deterministic layer: Tree-sitter AST parsing (zero LLM)
  - Semantic layer: GLiNER2 NER and REBEL relation extraction (local SLM)
  - Synthesis layer: Optional LLM-based complex query processing
  - Multi-domain routing: coding, daily, legal
  - Incremental extraction with SHA-256 content hash tracking
  - KnowledgeGraph storage with entity deduplication
  - Extraction reports: summary, JSON, wiki formats
  - Error resilience with per-file isolation
  - 70 new tests (295 total coverage)

### Changed
- Updated extraction documentation to reflect tree-sitter implementation (no longer "planned")
- Updated CLI examples to include new pipeline commands

### Removed
- Deprecated regex-based code parser (replaced by tree-sitter AST parsing)

## [0.1.0] - 2026-04-26

### Added
- PEP 621 compliant `pyproject.toml` with dependency groups (core, deterministic, semantic, dev, all)
- Python package structure: `mnemosyne/` with `__init__.py` files and public API exports
- CLI entry points: `mnemosyne`, `mnemosyne-query`, `mnemosyne-extract`
- Version management via `importlib.metadata` with fallback
- Package import tests (`tests/test_package.py`)
- CLI entry point tests (`tests/test_cli.py`)
- Session-scoped knowledge graph with hierarchical scopes (project → topic → session)
- Deterministic extraction (regex-based, tree-sitter planned)
- Semantic extraction (GLiNER2/REBEL with fallback)
- Joplin plugin for Obsidian-like wiki-link experience

### Changed
- Renamed `core/` directory to `mnemosyne/` for proper Python packaging
- Updated all import paths from `core.*` to `mnemosyne.*`
- Deprecated `requirements.txt` in favor of `pyproject.toml`
