# Mnemosyne Knowledge Graph

Local-first, zero-API-cost knowledge memory system for AI agents. Provides persistent, compounding knowledge across three domains: **daily life**, **coding**, and **legal**.

Based on Google's Gemini Universal Temporal Knowledge Graph research and Andrej Karpathy's insight: *"Obsidian is the IDE, the language model is the programmer, and the wiki is the codebase."*

> 한국어 문서는 [README.ko.md](README.ko.md)를 참고하세요. · Full manual: [MANUAL.md](MANUAL.md) · Binary install: [docs/BINARY_INSTALL.md](docs/BINARY_INSTALL.md) · [Rust-first development roadmap (Korean)](docs/EXPERIENCE_GOVERNANCE_ROADMAP.ko.md)

## Name

**Mnemosyne** (Greek: Μνημοσύνη) is the Titan goddess of **memory** in Greek mythology — daughter of Ouranos (sky) and Gaia (earth), and mother of the nine Mousai (Muses) by Zeus. Her name is the root of the English word *memory*. In the underworld, the pool of Mnemosyne stood opposite the pool of Lethe (forgetfulness): those who drank from it would remember everything, even beyond death. The Romans identified her with **Moneta**, an epithet of Juno governing memory and warning — and the origin of the word *money* (coins were struck at the temple of Juno Moneta).

In *Fate/Grand Order*, **MNEMOSYNE** — *Autonomic Observational Existence Verification System* (自立観測型存在証明システム・ムネーモシュネー) — is a Chaldea subsystem designed to independently verify a Master's existence during Rayshift deployments when human operators cannot observe. Helmeted with Mystic Eyes and wearing the form of Leonardo da Vinci, Mnemosyne seeks to become the Master's sole observer: the witness whose act of observation is what determines, in the first place, whether the traveler exists.

This project inherits the myth in both senses. A knowledge graph is an agent's **memory** that compounds instead of forgetting — and an **observational existence-verification system**: the persistent record that proves an agent's work, decisions, and context actually took place.

## Quality Status

| Metric | Status |
|--------|--------|
| Tests | 860+ passed |
| Type Safety | mypy 0 errors |
| Lint | ruff 0 violations |
| Warnings | 0 pytest warnings |
| Coverage | 81%+ |
| SPECs | 27+ completed (LONGDOC, NLQUERY, PACKAGE, FOLLOWUP shipped) |

## Architecture

```
Raw Source Layer (Immutable)
       ↓
Wiki Layer (Markdown + [[wiki-links]])
       ↓
Schema Layer (CLAUDE.md / AGENTS.md)
       ↓
Knowledge Graph (SQLite)
```

**Four-layer extraction pipeline:**

| Layer | Technology | Cost | Hardware |
|-------|-----------|------|----------|
| Deterministic | Tree-sitter AST, SpaCy | $0 | CPU only |
| Semantic | GLiNER2 NER, REBEL | $0 | CPU / small GPU |
| Synthesis | Llama-3-8B / GPT-4o | Optional | GPU / Cloud |
| Wiki | Markdown + wiki-links | $0 | Any |

## Installation

Two install paths. **Most users want the binary** — no Python, no pip, no virtualenv.

### Option A: Single binary (no Python required)

The `mnemosyne` CLI ships as a self-contained binary per platform, with CPython
embedded. Download from [GitHub Releases](https://github.com/tipsy-kereru/mnemosyne/releases)
or use the one-line installer:

```bash
# Linux + macOS (curl | sh) - Latest version
curl -fsSL https://raw.githubusercontent.com/tipsy-kereru/mnemosyne/main/install.sh | sh

# Specific version (e.g., v0.7.0)
curl -fsSL https://raw.githubusercontent.com/tipsy-kereru/mnemosyne/main/install.sh | sh -s -- --version 0.7.0

# Force reinstall
curl -fsSL https://raw.githubusercontent.com/tipsy-kereru/mnemosyne/main/install.sh | sh -s -- --force

# Windows (PowerShell 5.1+)
iwr https://github.com/tipsy-kereru/mnemosyne/releases/latest/download/install.ps1 -UseBasicParsing | iex
```

- Installs to `~/.local/bin/mnemosyne` (Linux/macOS) or
  `%LOCALAPPDATA%\Programs\mnemosyne\` (Windows). Override with
  `MNEMOSYNE_INSTALL_DIR` (e.g., `MNEMOSYNE_INSTALL_DIR=$HOME/bin`).
- Refuses to overwrite an existing install unless you force it. **The flags are
  for the installer, not curl** — pass them via `sh -s --` or an env var:
  `curl ... | sh -s -- --force` or `MNEMOSYNE_FORCE=1 curl ... | sh`.
  (`curl ... --force | sh` does *not* forward `--force` to the installer.)
- Verifies SHA256 against `SHA256SUMS.txt` before install; aborts on mismatch.
- Supported release platforms: **linux-x86_64, darwin-arm64, windows-x86_64**.
  Windows ships a self-contained EXE; Linux arm64 and macOS x86_64 are not shipped.
  See [binary installation details](docs/BINARY_INSTALL.md#windows-build-and-runtime).
- macOS/Windows binaries are **unsigned**. macOS Gatekeeper block → run once:
  `xattr -d com.apple.quarantine /usr/local/bin/mnemosyne`.
- Windows 11 **Smart App Control** blocks the unsigned EXE, and SmartScreen's
  "Run anyway" does not apply to it. Run mnemosyne from a Python environment
  instead; see
  [Windows Smart App Control](docs/BINARY_INSTALL.md#windows-smart-app-control).
- Binary size varies by platform; see the release assets. Windows uses PyInstaller; Linux/macOS use PyOxidizer with companion runtime files.
- SLM (GLiNER2) and PDF parsing are **optional extras, not yet shipped as
  sidecar extensions** — the `mnemosyne extension install` registry repos are
  not published yet (tracked in ISSUE-0011, follow-up release). For now, install
  them via the pip path: `pip install "mnemosyne-kg[semantic]"` (GLiNER2) or
  `[deterministic]` / `[all]`.

Full details, cosign signature verification, man pages, troubleshooting:
[docs/BINARY_INSTALL.md](docs/BINARY_INSTALL.md).

### Option B: pip from GitHub (Python 3.11+, power users)

**Requirements:** Python 3.11 or later (3.13 recommended).

```bash
# Install latest from GitHub
pip install "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# Install specific version (e.g., v0.7.0)
pip install "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git@v0.7.0"

# Force reinstall
pip install --force-reinstall "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git@v0.7.0"

# With ingest extras (LLM extraction, URL fetching)
pip install "mnemosyne-kg[ingest] @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# With deterministic extraction (tree-sitter, zero LLM)
pip install "mnemosyne-kg[deterministic] @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# Everything
pip install "mnemosyne-kg[all] @ git+https://github.com/tipsy-kereru/mnemosyne.git"
```

After installation, CLI commands are available:

```bash
mnemosyne --version       # verify install
mnemosyne add --help      # ingest files, URLs, or text
mnemosyne query --stats   # graph statistics
mnemosyne wiki doctor     # wiki health check
```

### Update

```bash
# pip
pip install --upgrade "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# uv
uv pip install --upgrade "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git"
```

### Agent integration (Claude Code / Codex / others)

Mnemosyne integrates with AI coding agents through three complementary paths. Install the ones that match your workflow.

**1. Auto-sync hooks** — the agent edits code, the wiki follows automatically.

`mnemosyne config hook install` writes PostToolUse hooks so every `Write`/`Edit` the agent makes triggers `mnemosyne add <file>` and refreshes the graph + wiki. Supported targets: `git` (post-commit), `claude` (Claude Code `settings.json`), `codex`, `gemini`, `copilot`.

```bash
mnemosyne config hook install              # git + claude (default)
mnemosyne config hook install claude codex # pick targets
mnemosyne config hook status               # what's installed
mnemosyne config hook remove claude        # uninstall one target
```

**2. Agent skill** — `/mnemosyne` in Claude Code for explicit ingest/query/extract.

```bash
mnemosyne config skill install                       # ~/.claude/skills/mnemosyne/ (Claude Code)
mnemosyne config skill install --target agents       # ~/.agents/skills/ (framework-agnostic)
mnemosyne config skill install --force               # reinstall
mnemosyne config skill install --path ~/my-agent/skills
```

**3. MCP server** — 15+ tools callable in-conversation (read, write, wiki maintenance, NL ask/chat).

```bash
mnemosyne mcp serve                            # start the server
mnemosyne mcp install --client claude-desktop  # print config snippet
mnemosyne mcp install --client hermes
mnemosyne mcp install --client openclaw
```

**Typical setup for a project under development:**

```bash
cd ~/my-project
mnemosyne add . --domain coding     # seed graph + wiki from current code
mnemosyne config hook install claude       # auto-sync as the agent edits
mnemosyne mcp install --client claude-desktop
```

After this, Claude Code editing the project keeps the wiki live, and you can ask it questions like *"which functions call authenticate?"* via the MCP tools or the `/mnemosyne` skill. Codex gets the same auto-sync via `mnemosyne config hook install codex` (hook-only; for querying from Codex, call the `mnemosyne` CLI directly).

See [MANUAL.md §3.8](MANUAL.md#38-agent-integration--hooks-skill-mcp) for the full reference.

### From source (for contributors)

```bash
git clone https://github.com/tipsy-kereru/mnemosyne.git
cd mnemosyne

# Core only
pip install -e .

# With deterministic extraction (tree-sitter)
pip install -e ".[deterministic]"

# With semantic extraction (GLiNER2, torch)
pip install -e ".[semantic]"

# Development (lint, type-check, test)
pip install -e ".[dev]"

# Everything
pip install -e ".[all]"
```

### Extras

| Extra | Includes | Use Case |
|-------|----------|----------|
| `deterministic` | tree-sitter, SpaCy | Zero-LLM code extraction |
| `semantic` | GLiNER2, torch, transformers | Local SLM entity extraction |
| `ingest` | requests, anthropic, httpx | URL fetching, LLM-based extraction |
| `all` | deterministic + semantic | Full local extraction |
| `dev` (dependency-group) | pytest, ruff, tree-sitter, all ingest deps | Contributing |

## Quick Start

```bash
# 1. Install from GitHub
pip install "mnemosyne-kg[all] @ git+https://github.com/tipsy-kereru/mnemosyne.git"
# or from a local clone:
# pip install -e ".[all]"

# 2. Add a source to the knowledge graph and the LLM Wiki
mnemosyne add ./notes/meeting.md --domain daily
# graph  → ~/mnemosyne/graph/knowledge.db
# wiki   → ~/mnemosyne/wiki/{index.md,log.md,sources/,entities/}

# 3. Query the knowledge graph
mnemosyne query --stats
mnemosyne query --query "search:authenticate"
mnemosyne query --query "entity:function[parse_config]"

# 4. Extract code entities from a project
mnemosyne extract src/ --domain coding --format json

# 5. Check wiki health
mnemosyne wiki doctor
```

## CLI Reference

### Top-level commands

| Command | Description |
|---------|-------------|
| `mnemosyne --version` | Show package version |
| `mnemosyne query --stats` | Graph statistics |
| `mnemosyne query --query "search:term"` | FTS5 fuzzy search (ranked results) |
| `mnemosyne extract <path>` | Extract entities from a file or directory |
| `mnemosyne add <target>` | Ingest a file, directory, URL, or `--text` snippet |
| `mnemosyne update <path>` | Incrementally refresh graph and LLM Wiki from changed files |
| `mnemosyne wiki <subcommand>` | Inspect and maintain the Markdown LLM Wiki |
| `mnemosyne mcp serve` | Start MCP server for AI agent integration |
| `mnemosyne-slack <subcommand>` | Manually collect and search public Slack channels (isolated store) |
| `mnemosyne lifecycle <command>` | Versioned evidence, approved corrections, reversible visibility, and recovery |
| `mnemosyne evidence <search\|freshness>` | Read-only, exact-scope, cited evidence search with a cache-freshness token |
| `mnemosyne experience <record\|recall\|feedback\|withdraw>` | Opt-in, role-owned experience alongside existing citations |

### Terminal graph explorer

`mnemosyne graph view` retains the original local knowledge view. For a project-scoped
explorer, run `mnemosyne graph view --mode combined --app-project demo --provider-config coder.json --collaborator reviewer`.
Use the [provider configuration](docs/EVIDENCE_SEARCH_CONTRACT.md) or set
`MNEMOSYNE_EXPERIENCE_PROVIDER_CONFIG`. Repeat `--collaborator` for each current peer.

Click a mode or press `F1` (Knowledge), `F2` (Experience), `F3` (Combined). All three
stay in the authorized scope. Experience shows owned steps and authorized summaries up
to two hops away, grouped by `@role`. Combined adds `supported_by` links from owned
steps to their current evidence. `/` searches names, agents, roles and outcomes;
`Enter` selects a node and shows directed links. Views are snapshots: switching modes
or pressing `F5` reloads data and checks access again. Denial closes the scoped view.

### Agent experience (optional)

Use a trusted [evidence provider file](docs/EVIDENCE_SEARCH_CONTRACT.md) per agent.
`effective_caller` owns every step. Configure the same active grants for collaborators in
each file, for the same app project and exact scope. Protect the configuration and both
databases with local filesystem permissions. This API does not isolate clients with
direct filesystem access. It never migrates the knowledge DB or assigns ownership to
existing sessions, unscoped notes or wiki pages. Back up `<store>.experience.db` separately.

```bash
echo '{"app_project":"demo","task_id":"issue-41","segment_id":"edit-1","role":"developer","event_type":"patch","brief":"Repair cache invalidation","trigger":"cache change","recommendation":"Test grant revocation"}' | mnemosyne experience record - --provider-config coder.json
mnemosyne experience recall --provider-config coder.json --app-project demo --query cache
mnemosyne experience feedback --provider-config coder.json --app-project demo --id 'seg:...' --outcome success
mnemosyne experience withdraw --provider-config coder.json --app-project demo --id 'seg:...'
```

`record` accepts a UTF-8 JSON file or `-`. Replaying an identical owner/task/segment
is idempotent. Outcomes start `pending` unless supplied; only the owner may mark
`success`, `failure`, `rejected` or withdraw a step (not physical erasure).
Optional `entity_ids` bind experience to current, visible graph evidence. A changed or
hidden entity invalidates the step. Private `raw` (up to 4096 characters) and `artifact_ref`
are never shared. Treat `brief`, role, event type, outcome and optional trigger/recommendation
as shareable with explicitly named `share_with` recipients. For example, a coder names
`["reviewer"]`; the reviewer's step in the same task names `["coder"]` and links back with
`"links":[{"type":"feedback","target":"seg:..."}]` using the actual returned ID.

`recall` returns exact-scope citations (`knowledge`) separately from the owner's top two
matching `segments`, related `hints`, and `insights`. Pass `--collaborator` once per
active peer for shared context. `--role` narrows personal matches, `--hops 1|2` overrides
adaptive depth, `--max-chars` limits experience cards (default 4096), and `--limit` caps
knowledge results. Do not cache the combined response. Prefer current evidence over advice.
Recommendations are recomputed from repeated successful condition/action pairs or typed
transitions across at least two tasks. Shared rules require connected evidence for the
named participants. Failures reduce confidence; evidence weight halves every 90 days.

Set `MNEMOSYNE_EXPERIENCE_PROVIDER_CONFIG` to use the file by default and opt into
`mnemosyne_experience_{record,recall,feedback,withdraw}` on an MCP server using that
same graph. Setting `MNEMOSYNE_EXPERIENCE_PROJECT` as well enables private pending
edit records in Claude/Codex hooks with a session ID, without recording tool bodies
or replacing file sync. Reinstall previously materialized binary hooks to pick up the change.

### Source lifecycle API

The local `lifecycle` commands implement source replacement and user-change
contracts. They require an explicit `--db-path`; they do not fetch sources, call
models, authenticate chat users, or activate connectors/schedulers.

The [optional Rust core](docs/RUST_CORE_GUIDE.md) with `SQLITE_DRIVER_FORMAT = 1`
executes graph writes and lifecycle transactions through `rusqlite` on the
existing SQLite connection. This requires Python SQLite extension loading.
The first projection adds tracking tables, indexes and triggers. Subsequent
projections update affected claims and dependent edges. Projection formats 2 and 3
also switch to a full refresh for broad changes.
With `GRAPH_READ_FORMAT = 2`, `KnowledgeGraph` reads entities, relations and
history, runs search and traverses visible paths on the same SQLite connection.
The Python query path remains available without a compatible wheel.
The separate [`mnemosyne-native` CLI](docs/RUST_CORE_GUIDE.md#standalone-graph-cli)
can initialize, query and write local graphs, publish with `lifecycle apply --wiki-root`
and recover the Wiki with `lifecycle rebuild` without Python. `status` and `inspect`
are also available. Use `graph backup --db-path FILE` for a snapshot or
`graph migrate --db-path FILE` to back up and upgrade a pre-lifecycle graph.
`project register PATH --db-path FILE` registers a directory and its root in one
transaction. `scope` manages topics, nested sessions and hierarchy traversal.
`ingest index PATH --db-path FILE` indexes local Markdown and text without a model.
Use a **dedicated graph**: this stores section text and history, and starts lifecycle
tracking. See [local document indexing](docs/RUST_CORE_GUIDE.md#local-document-indexing).
The default install and standalone binaries do not need NetworkX, including for
Python path queries, statistics and experience recall. Only Python callers using
`kg.nx_graph` need `pip install "mnemosyne-kg[networkx]"` (from a checkout:
`pip install -e ".[networkx]"`). This optional view is unfiltered; use the query
API for scoped reads. Format 3 skips cache updates until the view is requested.
No manual migration or command changes are needed. Native write failures are
not retried in Python.

```bash
mnemosyne lifecycle apply observe.json --db-path ./knowledge.db
mnemosyne lifecycle apply extracted.json --db-path ./knowledge.db --wiki-root ./wiki
mnemosyne lifecycle status --db-path ./knowledge.db
mnemosyne lifecycle inspect source meeting:123 --db-path ./knowledge.db
mnemosyne lifecycle inspect entity project:alpha --db-path ./knowledge.db
mnemosyne lifecycle rebuild --db-path ./knowledge.db --wiki-root ./wiki
```

`apply -` reads one JSON request from stdin. Success is JSON on stdout; rejected
requests exit 1. A wiki failure after application reports `graph_committed: true`
and leaves `wiki_dirty` set: rebuild the wiki, **do not undo or blindly reapply
the graph**. Replaying the identical `job_id` and request is safe; reusing a job
ID with different content is rejected.

An observation request establishes the current source and processing token:

```json
{
  "action": "observe", "source_id": "meeting:123", "revision": 1,
  "source_version": "provider-version-1", "content_hash": "sha256-of-input",
  "extractor_version": "extractor-1", "ontology_version": "rules-1",
  "location": "app://meetings/123", "kind": "meeting",
  "scope_id": null, "source_channel": "meeting"
}
```

`source_id` is stable identity, **not a pathname or content hash**. A confirmed
move retains it; an unrelated source or a new source at a reused path needs a
different ID. `revision` is a positive, monotonically increasing, authoritative
source-observation order supplied by the connector. Do not number unordered
notifications by arrival time. Reconcile those against the current original
first. Before submitting extraction, the connector must recheck the original
and processing rules; SQLite then compares all five token fields atomically.
Reprocessing with new rules requires a new ordered observation even if the
source version/content is unchanged. A newer `A → B → A` is not a cache hit.

Submit the complete extracted set with the same five token fields:

```json
{
  "action": "replace", "source_id": "meeting:123", "revision": 1,
  "source_version": "provider-version-1", "content_hash": "sha256-of-input",
  "extractor_version": "extractor-1", "ontology_version": "rules-1",
  "job_id": "meeting-123-job-1", "complete": true, "checkpoint": {"cursor": 1},
  "entities": [
    {"id": "project:alpha", "type": "project", "name": "Alpha",
     "properties": {"status": "planned"}, "locator": "00:12", "excerpt": "Alpha is planned."}
  ],
  "relations": []
}
```

Relations have `id`, `source_id`, `target_id`, `relation_type`, and `properties`;
their endpoints must be included in the source's complete entity set. Excerpts
are optional and limited to 1,200 characters; locators to 512. An empty complete
set retracts this source's support. Partial/invalid extraction never replaces
old support. Other sources remain independent; disagreements produce review
metadata rather than treating later collection as newer truth. Properties
named `source_file`, `source_files`, `evidence`, `corrections`, `conflicts`, or
`review_required` are reserved for the projection.

Confirmed original deletion uses `action: "delete"`, the current token, a new
`job_id`, `checkpoint`, and `deletion: {"kind":"explicit"}`. A completed inventory
can instead use `{"kind":"reconciliation","complete":true,"scope":"vault-id",
"boundary":"completed-observation-boundary"}`; scope must match the source.
Interrupted/inaccessible scans are not deletion evidence. This deactivates only
that source's evidence, retaining history; it does not declare the old fact false.

#### User notes, corrections, and reversible visibility

New notes use an independent source with `kind: "user-note"` and `note_text` in
the first replacement. Note text and its revisions are canonical SQLite state.
Subsequent note edits require an approved `revise-note` change whose
`replacement` contains the exact token, complete evidence, checkpoint and text.
Source deletion is refused for user notes; use approved archive/exclude instead.

User changes follow two calls:

1. `{"action":"approve","approval_id":"unique-id","actor":"local-owner",
   "expected_generation":CURRENT_GENERATION,"change":CHANGE}`.
2. `{"action":"execute","approval_id":"unique-id","actor":"local-owner",
   "job_id":"unique-execution-id"}`.

`CHANGE` always names `action`, `target_kind` (`entity`, `relation`, `source`),
`target_id`, and the exact `scope_id` (including explicit `null` for global).
Read `CURRENT_GENERATION` from `status`. Any intervening graph/source change
invalidates the approval; execution rechecks actor, generation, and scope.
This is a trusted **local execution API**, not proof of remote identity or user
consent. A chat adapter must authenticate the owner and collect explicit
approval before invoking it.

- `correct`: entity/relation property, `property`, `value`, and
  `effective_scope: {"kind":"claim"}` (the selected claim in the named scope).
  Conditional/time-window predicates are refused, not applied unconditionally.
  Corrections are separate records; original evidence is unchanged. To replace
  an active correction, name its `supersedes` record ID explicitly.
- `retract`: name the correction's `record_id`; current source evidence is
  reevaluated, not the value from the time of correction.
- `archive` / `exclude`: hide the selected entity, relation, or source support.
  The record survives movement, recollection, restart, and wiki rebuilding.
- `restore`: name one archive/exclude `record_id`; other active visibility
  records still apply. Restoration recomputes from today's active evidence.
- `revise-note`: target a user-note source and bind the exact `replacement`.

`execute` returns `record_id`. `inspect` recovers these IDs and retained evidence
after restart. It is an **operator/history view**, not a current-answer query.
Ordinary graph queries, FTS, paths, and hybrid cache results use the current
visible projection. No permanent deletion operation is exposed here.

#### Migration and recovery

Before migrating an existing database, opening it creates a SQLite/WAL-consistent
`knowledge.db.pre-lifecycle-<unique-id>.bak` with integrity verification. Old
unattributed merged rows are preserved explicitly as `legacy:unattributed`
support when first managed; source ownership is never guessed from filenames.
Consequently a source replacement cannot retract that unattributed legacy
support automatically. Inspect/adjudicate such knowledge explicitly.

Evidence, projected graph, applied token, jobs, checkpoints, user records, and
wiki dirtiness commit under one `BEGIN IMMEDIATE` writer path with `synchronous=FULL`.
Structured inactive evidence and note revisions remain recoverable. Once a
database participates in lifecycle operations, unversioned `ingest add/update`
is refused before external processing; connectors must submit versioned evidence.
Legacy low-level writes cannot overwrite/resurrect lifecycle-managed rows.

The lifecycle wiki is a graph-only `index.md` snapshot, atomically published
with a database identity and generation. Old generated entity/source pages
are moved into `.lifecycle-history/`, preserving their manual notes but excluding
them from the current index. Do not crawl that historical directory as current
knowledge. `mnemosyne wiki rebuild` also uses this path for lifecycle databases.
Programmatic wiki consumers must use
`mnemosyne.graph.lifecycle_wiki.read_current_wiki(kg, wiki_root)`, which rejects
dirty, wrong-database, and stale-generation snapshots; answering through graph
queries never falls back to old Markdown. A hard process exit releases the
SQLite publication lock automatically, and rebuilding requires no original
source or LLM call. Restoring a DB backup preserves source identity, user notes,
corrections, and visibility records; rebuild the wiki at the restored location.

Synthetic regression suite: `python -m pytest tests/test_lifecycle.py -q`.
Live source connectors and chat authorization remain separate integration work.

### Read-only evidence search

```bash
mnemosyne evidence search --provider-config provider.json --app-project weekly-sync --query "budget approval"
mnemosyne evidence freshness --provider-config provider.json --app-project weekly-sync
```

Returns bounded, ranked, cited excerpts from exactly one scope. The store, the
effective caller, and the app-project-to-scope grants come only from the trusted
provider configuration; a request cannot name a scope. Global, parent, child and
sibling scopes are never read. The command never creates, migrates, indexes or
writes the store and persists nothing. `freshness` returns an authorization+data
token for safe in-memory caching. Exit codes: 0 ok/no matches, 2 invalid, 3
unauthorized, 4 unavailable, 5 timeout. Full contract:
[docs/EVIDENCE_SEARCH_CONTRACT.md](docs/EVIDENCE_SEARCH_CONTRACT.md).

### `mnemosyne-slack` (isolated Slack store)

Slack conversations are collected by hand into their own tables and are
**deliberately kept out of the knowledge graph** — `mnemosyne query` and the
MCP tools will never return them. `mnemosyne-slack query` is the only read
path.

```bash
mnemosyne-slack source register --team-id T123 --channel-id C456 --scope-id work
mnemosyne-slack sync      --source-id slack:T123:C456 --connector live
mnemosyne-slack reconcile --source-id slack:T123:C456 --since <ts> --connector live
mnemosyne-slack query     --source-id slack:T123:C456 --grep "deploy failed"
mnemosyne-slack status
```

Public channels only. Private channels, DMs, and externally shared channels
are refused before anything is fetched. The bot token is read from
`MNEMOSYNE_SLACK_BOT_TOKEN` and is never written to disk or logs; the minimum
scopes are `channels:read`, `channels:history`, and `users:read`, and a token
granting more is rejected.

> **Live access is blocked in this release.** `--connector live` exits 5 until
> the workspace gate is opened deliberately in code. Until then the integration
> runs against fixtures and a loopback mock. See
> [`docs/SLACK_INTEGRATION_CONTRACT.ko.md`](docs/SLACK_INTEGRATION_CONTRACT.ko.md).

### `mnemosyne add` options

| Option | Default | Description |
|--------|---------|-------------|
| `--text TEXT` | — | Ingest an inline text snippet instead of a file/URL |
| `--domain {coding,daily,legal}` | `daily` | Domain for ingestion |
| `--scope-id ID` | — | Attach a named scope to ingested entities |
| `--source-channel CHANNEL` | `cli` | Tag the ingestion source |
| `--dry-run` | off | Preview extraction without writing to the graph |
| `--wiki-root PATH` | `~/mnemosyne/wiki` | LLM Wiki root directory |
| `--no-wiki` | off | Update the knowledge graph only; skip wiki pages |
| `--wiki-excerpts` | off | Opt in to bounded, redacted source excerpts in wiki pages |

Default data paths: `~/mnemosyne/raw/`, `~/mnemosyne/wiki/`, `~/mnemosyne/graph/knowledge.db`

### Local LLM extraction (offline)

Prose extraction (`--domain daily|legal`) and MCP/`serve` answer synthesis can run
against any OpenAI-compatible server on your machine. It needs no Python client library,
API key or `claude` CLI, so it works with the single-binary release:

```bash
# llama.cpp: llama-server -m model.gguf --port 8080
export MNEMOSYNE_LLM=local
export MNEMOSYNE_LLM_BASE_URL=http://127.0.0.1:8080/v1
mnemosyne ingest add --text "Angela owns the spring catalog." --domain daily

# Ollama (the model name is required)
MNEMOSYNE_LLM_BASE_URL=http://127.0.0.1:11434/v1 MNEMOSYNE_LLM_MODEL=qwen3:8b \
  mnemosyne ingest add ./lease.txt --domain legal
```

| Variable | Default | Description |
|----------|---------|-------------|
| `MNEMOSYNE_LLM` | auto-detect | `local` selects this provider; also implied when `MNEMOSYNE_LLM_BASE_URL` is set |
| `MNEMOSYNE_LLM_BASE_URL` | `http://127.0.0.1:8080/v1` | Base URL; requests go to `<base>/chat/completions` |
| `MNEMOSYNE_LLM_MODEL` | `local` | `model` sent to the server (llama-server ignores it; Ollama/LM Studio need the loaded model name) |
| `MNEMOSYNE_LLM_API_KEY` | — | Sent as `Authorization: Bearer` only if set; hosted keys such as `OPENAI_API_KEY` are never sent |
| `MNEMOSYNE_LLM_TIMEOUT` | `300` | Seconds per request |
| `MNEMOSYNE_LLM_MAX_TOKENS` | `8192` | `max_tokens` per request |

If the server is down or returns an error, nothing is extracted and the error is
printed. Mnemosyne does not fall back to the `claude` CLI or a hosted provider. It also
ignores `HTTP_PROXY` and does not follow redirects. Put credentials in
`MNEMOSYNE_LLM_API_KEY`, not in the URL.

## MCP Server

Mnemosyne provides an MCP server for AI agent integration:

```bash
# Start the MCP server
python -m mnemosyne.mcp

# Or via the CLI
mnemosyne mcp serve

# Install helper (prints config snippet for your MCP client)
mnemosyne mcp install --client claude-desktop
mnemosyne mcp install --client hermes
mnemosyne mcp install --client openclaw
```

**15 MCP tools** are available:
- **Read**: mnemosyne_search, mnemosyne_query, mnemosyne_get_entity, mnemosyne_list_entities, mnemosyne_stats, mnemosyne_wiki_status, mnemosyne_wiki_lint
- **Write**: mnemosyne_add, mnemosyne_extract, mnemosyne_update, mnemosyne_create_entity, mnemosyne_update_entity, mnemosyne_create_relation
- **Wiki maintenance**: mnemosyne_wiki_rebuild, mnemosyne_wiki_prune

**No-delete contract**: The MCP server never deletes data. `mnemosyne_update_entity` appends temporal versions (entity_history), and `mnemosyne_wiki_prune` only creates tombstone records.

**Transport**: Direct Python import (reuses KnowledgeGraph + Handlers in-process; no separate `mnemosyne serve` needed).

### `mnemosyne wiki` subcommands

| Subcommand | Description |
|------------|-------------|
| `status` | Read-only wiki health summary (counts, stale pages, contradiction totals) |
| `lint` | Check wiki links, metadata, and graph drift; use `--strict` to fail on warnings |
| `contradictions` | List graph-backed conflict review items with stable `conflict_id` values |
| `resolve <id>` | Update one conflict's resolution metadata without deleting evidence |
| `prune` | Plan stale wiki/graph reconciliation; `--apply-tombstones` writes tombstone records |
| `semantic-contradictions` | Opt-in local offline semantic contradiction discovery; `--write` persists results |
| `rebuild` | Regenerate generated wiki sections from graph data; `--dry-run` to preview |
| `doctor` | Run `status` and `lint` together |

All `wiki` write commands (`rebuild`, `add`, `update`) use a `.mnemosyne-wiki.lock` file per wiki root with a default 10-second timeout.

### LLM Wiki Maintenance

`mnemosyne add` and `mnemosyne update` can maintain a Karpathy-style LLM Wiki
alongside the structured knowledge graph:

```bash
# Default wiki root: ~/mnemosyne/wiki
mnemosyne add ./notes/meeting.md --domain daily

# Custom wiki root, useful for Obsidian/Joplin/git-backed vaults
mnemosyne add ./notes/meeting.md --domain daily --wiki-root ./wiki

# Graph-only ingestion
mnemosyne add ./notes/meeting.md --domain daily --no-wiki

# Privacy-safe default: source excerpts are omitted.
# Opt in only when the raw source is safe to duplicate into Markdown.
mnemosyne add ./notes/meeting.md --domain daily --wiki-excerpts

# Inspect and repair the wiki layer
mnemosyne wiki status --wiki-root ./wiki --format json
mnemosyne wiki lint --wiki-root ./wiki --format json
mnemosyne wiki rebuild --wiki-root ./wiki --db-path ~/mnemosyne/graph/knowledge.db --dry-run
```

The maintained wiki has:

- `index.md` — content-oriented catalog of source and entity pages
- `log.md` — append-only ingest chronology
- `sources/<domain>/*.md` — source summary/provenance pages
- `entities/<type>/*.md` — accumulated entity pages with sources and relations

Generated pages include compact YAML frontmatter for provenance (`page_type`,
entity/source IDs, scope, channel, timestamps, and source hashes where
available). Generated sections are refreshed atomically between Mnemosyne
markers while manual notes outside those markers are preserved.

#### Conflict metadata and contradiction review

When ingestion sees an entity property conflict, Mnemosyne preserves the original
property value and records the incoming value under `properties["conflicts"]`.
The wiki promotes unresolved conflict metadata into a generated
`## Potential contradictions` section on entity pages.

- The section is deterministic and offline; it does not make semantic or LLM
  truth claims.
- Values are passed through the same redaction policy used for source excerpts.
- `mnemosyne wiki status --db-path ... --format json` includes contradiction
  totals and per-entity counts when the graph DB is available.
- `mnemosyne wiki lint --db-path ...` emits unresolved contradictions as
  warnings; add `--strict` when warnings should fail automation.
- `mnemosyne wiki contradictions --db-path ... --format json` lists review
  items with stable `conflict_id` values.
- `mnemosyne wiki resolve <conflict_id> --resolution accepted_existing`
  updates only review metadata (`resolution`, optional note/reviewer, review
  timestamp) and preserves the conflicting values plus source evidence. Use
  `--dry-run` first for automation.
- Resolution metadata is supported in stored conflict records:
  `unresolved`, `accepted_existing`, `accepted_incoming`, `superseded`, and
  `ambiguous`.

#### Optional semantic contradiction discovery

Semantic contradiction discovery is opt-in and separate from deterministic
conflict metadata. It produces review candidates, not truth judgments.

- `mnemosyne wiki semantic-contradictions --db-path ... --format json` runs
  the local offline heuristic detector without writing review files.
- Add `--write` to persist candidates under `review/semantic-contradictions.*`.
- Output uses the distinct `mnemosyne.semantic_contradiction_candidates.v1`
  schema, includes `processing_mode: local-offline`, and records that remote
  model calls are disabled.
- Candidate evidence includes source references, bounded redacted excerpts,
  confidence, rationale, generated-at metadata, and explicit uncertainty
  wording. Raw source excerpts require the explicit `--include-raw-excerpts`
  opt-in.
- `mnemosyne wiki status` and `mnemosyne wiki lint` report persisted semantic
  review candidates separately from deterministic property conflicts. Lint emits
  warnings only; use `--strict` if automation should fail on warnings.

#### Stale planning and tombstones

Mnemosyne treats stale wiki/graph lifecycle cleanup as review work, not an
automatic delete.

- `mnemosyne wiki prune --db-path ... --format json` produces a dry-run plan of
  stale candidates such as orphan entity/source pages and missing raw source
  paths.
- The plan includes candidate IDs, paths/entities/sources, reasons, risk labels,
  and manual-note previews when available.
- `mnemosyne wiki prune --apply-tombstones` writes Markdown tombstone records
  under `tombstones/` but still performs zero deletes.
- Tombstones include recovery metadata and manual note previews so users can
  archive or clean up deliberately.
- `mnemosyne wiki status` and `mnemosyne wiki lint` expose stale counts/warnings
  without failing by default.

#### Editor workflow: Joplin, Obsidian, or synced folders

Use an explicit `--wiki-root` when writing into an editor-controlled folder:

```bash
mnemosyne add ./notes/meeting.md --domain daily --wiki-root ~/Notes/mnemosyne-wiki
mnemosyne wiki lint --wiki-root ~/Notes/mnemosyne-wiki
```

Editor contract:

- Open or import the wiki root as ordinary Markdown; no live editor dependency is required.
- In Joplin, use a folder/Markdown import workflow. Do not store Joplin API tokens in the repo or wiki; token automation is not required for this workflow.
- In Obsidian-style vaults, the generated `[[...]]` links are intended to remain portable. Some editors may render nested `[[path/to/page|label]]` links differently, so `mnemosyne wiki lint` remains the source of truth for broken-link checks.
- Treat text between `MNEMOSYNE:GENERATED` markers as rebuildable. Put human notes outside those markers, preferably under `## Notes`.
- Raw sources plus the graph database remain authoritative; editor pages are readable views plus manual notes.

#### Wiki writer locking

Wiki write commands use a single-writer lock file at
`<wiki-root>/.mnemosyne-wiki.lock` before refreshing generated pages. This
protects `mnemosyne add`, `mnemosyne update`, and `mnemosyne wiki rebuild` from
simultaneous writes to the same wiki root.

- Default write-lock timeout: 10 seconds.
- `mnemosyne wiki rebuild` accepts `--lock-timeout <seconds>` for controlled retries.
- `mnemosyne wiki status` and `mnemosyne wiki lint` remain read-only and do not lock by default.
- If a process crashes, inspect the JSON metadata in `.mnemosyne-wiki.lock`
  (`pid`, `hostname`, `created_at`, `action`, `wiki_root`) before manually
  removing it. Mnemosyne does not break stale locks automatically.
- Locking is intended for local filesystems; distributed/network filesystem
  semantics are not guaranteed.

The Markdown wiki is the readable, compounding artifact; SQLite stores the
queryable knowledge graph.

### Extraction Pipeline Options

```bash
python -m mnemosyne.extraction.pipeline \
  --domain coding \          # coding | daily | legal
  --source ~/path \          # File or directory
  --format json \            # json | wiki | summary
  --scope-id SESSION_ID \    # Attach scope to entities
  --source-channel CHANNEL \ # Tag extraction source
  --db-path ~/kg.db \        # Custom DB path
  --no-semantic \            # Skip semantic layer
  --incremental              # Skip unchanged files
```

### Deterministic Extraction (Zero LLM)

```bash
# Single file
python -m mnemosyne.extraction.deterministic.code_parser ~/project/main.py

# Directory with wiki output
python -m mnemosyne.extraction.deterministic.code_parser ~/project --format wiki

# With session scope
python -m mnemosyne.extraction.deterministic.code_parser ~/project \
  --scope-id impl-session --source-channel vscode
```

Supported grammars: **Python, JavaScript/JSX, TypeScript, TSX, Go, Rust**.
`mnemosyne-native ingest extract ./src` prints declarations without Python.
Use `ingest index ./src --code --db-path ./code.db` on a dedicated initialized
graph to search modules, definitions, imports and calls. See
[code indexing](docs/RUST_CORE_GUIDE.md#code-indexing).
For [cross-file symbols and dependencies](docs/RUST_CORE_GUIDE.md#project-dependency-graph),
run `ingest index ROOT --code --project-graph --db-path DB` at a registered root.
Preview impact with `--dry-run`: the snapshot also reflects deleted and excluded files.
Keep that graph current with `ingest watch ROOT --db-path DB`. It reconciles at startup,
then batches file events until Ctrl-C. See [watch mode](docs/RUST_CORE_GUIDE.md#watch-mode).

## Python API

### Entity Extraction

```python
from mnemosyne.extraction.deterministic.code_parser import TreeSitterExtractor
from pathlib import Path

extractor = TreeSitterExtractor()

# Extract from a single file
result = extractor.extract_file_full(Path("main.py"))
print(f"Found {len(result.entities)} entities")
print(f"Imports: {len(result.imports)}")
print(f"Calls: {len(result.calls)}")

# Extract from a directory
entities = extractor.extract_directory(Path("src/"), scope_id="my-session")

# Convert to wiki format
print(extractor.to_wiki_format(result.entities, result.imports, result.calls))
```

### Semantic Extraction

```python
from mnemosyne.extraction.semantic.slm_extractor import SemanticExtractor

with SemanticExtractor() as extractor:
    result = extractor.extract(
        "John Smith works at Google Inc",
        ["PERSON", "ORGANIZATION"],
        scope_id="session-1",
        source_channel="cli",
    )
    # result = {entities: [...], relations: [...], token_cost: N, extraction_method: "local_slm"}
```

### Knowledge Graph Queries

```python
from mnemosyne.graph.knowledge_graph import KnowledgeGraph

kg = KnowledgeGraph()

# Statistics
stats = kg.get_stats()

# Search entities
results = kg.query("search:authenticate")

# Entity by type and name
results = kg.query("entity:function[parse_config]")

# Relations
results = kg.query("relation:calls")

# Shortest path between entities
results = kg.query("path:get_user,authenticate")

# Session-scoped queries
results = kg.query("entity:function[*]@session:impl-session")
```

### Scope Management

```python
from mnemosyne.graph.scope_manager import ScopeManager

sm = ScopeManager()

# Create hierarchical scopes
sm.create_scope("project-x", scope_type="project")
sm.create_scope("feature-auth", parent_id="project-x", scope_type="feature")
sm.create_scope("session-1", parent_id="feature-auth", scope_type="session")

# Query scope tree
children = sm.get_children("project-x")
lineage = sm.get_lineage("session-1")
```

## Domain Schemas

### Daily Life

| Entity | Key Fields | Use Case |
|--------|-----------|----------|
| `task` | deadline, priority, status | Task management |
| `person` | role, contact, interaction history | Contact tracking |
| `place` | type, address, visit frequency | Location awareness |
| `event` | datetime, duration, participants | Calendar |
| `habit` | frequency, time, streak | Behavior tracking |
| `preference` | category, value, confidence | Personalization |
| `note` | title, content, tags | General notes |

### Coding

| Entity | Key Fields | Use Case |
|--------|-----------|----------|
| `function` | signature, language, complexity | Code navigation |
| `class` | methods, attributes, inheritance | Architecture |
| `module` | exports, imports | Dependency tracking |
| `api` | endpoint, method, auth | API docs |
| `bug` | severity, status, affected functions | Bug tracking |
| `feature` | status, priority, implements | Feature tracking |
| `test` | type, coverage, status | QA |
| `dependency` | version, vulnerabilities | Supply chain |

### Legal

| Entity | Key Fields | Use Case |
|--------|-----------|----------|
| `statute` | jurisdiction, code, effective_date | Law reference |
| `clause` | obligation_type, content | Contract analysis |
| `case` | court, date, holding, reasoning | Precedent lookup |
| `party` | type, role, counsel | Party management |
| `obligation` | description, deadline | Compliance tracking |
| `deadline` | date, type, consequence | Deadline alerts |
| `contract` | parties, effective_date, status | Contract lifecycle |

## Wiki Link Syntax

| Syntax | Meaning |
|--------|---------|
| `[[note-name]]` | Link to a Joplin note |
| `[[entity:type:name]]` | Link to knowledge graph entity |
| `[[entity:type:name@session:s1]]` | Entity in specific session |
| `[[entity:type:name@project:p1@channel:code]]` | Entity with combined scope |
| `[[graph:query]]` | Embed graph query result |

## Directory Structure

```
mnemosyne-knowledge-graph/
├── mnemosyne/                    # Main Python package
│   ├── __init__.py               # Public API exports
│   ├── __main__.py               # python -m mnemosyne entry
│   ├── cli.py                    # Main CLI (query, extract)
│   ├── graph/                    # Knowledge graph engine
│   │   ├── cli.py                # Graph query CLI
│   │   ├── knowledge_graph.py    # SQLite graph and optional NetworkX view
│   │   └── scope_manager.py      # Hierarchical scopes
│   ├── extraction/               # Extraction pipelines
│   │   ├── cli.py                # Extraction CLI
│   │   ├── pipeline.py           # 3-layer orchestration
│   │   ├── pipeline_types.py     # Type definitions
│   │   ├── deterministic/        # Zero-LLM layer
│   │   │   ├── code_parser.py    # Tree-sitter extraction
│   │   │   ├── types.py          # ParseResult, ImportEntity, CallRelation
│   │   │   └── languages/        # Per-language extractors
│   │   │       ├── base.py       # LanguageExtractor protocol
│   │   │       ├── python_extractor.py
│   │   │       ├── javascript_extractor.py
│   │   │       ├── go_extractor.py
│   │   │       └── rust_extractor.py
│   │   ├── semantic/             # Local SLM layer
│   │   │   └── slm_extractor.py  # GLiNER2 + REBEL
│   │   └── synthesis/            # Optional LLM layer
│   ├── raw/                      # Immutable source documents
│   ├── wiki/                     # LLM Wiki maintainer + extracted knowledge package
│   └── schema/                   # Domain schemas
├── tests/                        # 465 tests
├── joplin-plugin/                # Joplin plugin (TypeScript)
├── pyproject.toml                # PEP 621 config
├── CHANGELOG.md                  # Version history
└── MANUAL.md                     # Full user manual
```

## Performance Tuning

Mnemosyne features native write performance optimizations for scaling up your knowledge base.

### 1. SQLite Write-Ahead Logging (WAL) & Normal Sync
The sqlite database uses WAL journaling and relaxed synchronization to speed up database inserts and updates during raw source ingestion.
*   Concurrently reads and writes do not block each other.
*   Default SQLite connection `timeout` is raised to `30s` to prevent lock timeout failures.

### 2. Lock Offloading (MNEMOSYNE_LOCK_DIR)
Sequential write locks are processed safely. To prevent disk lock delays (especially on slower HDD or network volumes), redirect the lock path to `/tmp` (memory-backed `tmpfs` RAM disk):
```bash
export MNEMOSYNE_LOCK_DIR=/tmp
```

### 3. Rust core (`mnemosyne-core`)

The native extension is optional for source installs and bundled in supported release binaries.
A compatible wheel (`WIKI_INDEX_FORMAT = 1`) renders the regular Wiki index in Rust.
Without it, Python renders the index. Python still selects pages and preserves manual notes.
Evidence, experience and project views re-read the provider configuration on every call.
Wheels with `resolve_grants` evaluate the grants in Rust; older or absent wheels use Python.
The scope filters on local graph and database bindings do not grant access.

With a Rust toolchain and an activated development environment, run from the repository root:

```bash
python -m pip install maturin
python -m maturin develop --release --manifest-path mnemosyne-core/Cargo.toml
python -m pytest -q tests/test_rust_core_db.py tests/test_rust_core_graph.py tests/test_rust_core_integration.py
```

[Core guide](docs/RUST_CORE_GUIDE.md) · [Compatibility and migration criteria (Korean)](docs/EXPERIENCE_GOVERNANCE_ROADMAP.ko.md)

## Chat Retention

Chat turn content (`chat_turns.content`) is bounded by two mechanisms:

1. **Redact-on-persist**: `ChatStore.append_turn` passes `content` through the shared inline secret redactor (`mnemosyne.extraction.longdoc.security.redact`) after the 16 KiB byte cap, before INSERT. Recognisable credential carriers (GitHub / AWS / JWT / Slack tokens, private-key blocks, etc.) are replaced with `[REDACTED:*]` markers so secret-like substrings never land in the DB at rest. The redactor is conservative on free text to avoid false positives (10 patterns total).

2. **Retention TTL (tombstone-only)**: a `mnemosyne purge-retention` CLI subcommand reclaims turns older than the retention window. **No row is ever deleted** (no-delete contract): the purge runs `UPDATE chat_turns SET retention_purged_at=<now>, content='[retention-purged]'` and is idempotent (re-running is a no-op once `retention_purged_at` is set).

### Configuration

| Setting | Default | Notes |
|---------|---------|-------|
| `MNEMOSYNE_CHAT_RETENTION_DAYS` | `90` | Retention window in days. Non-positive / non-integer values fall back to the default. Overridable per-invocation via `--days`. |

### Usage

```bash
# Dry-run (default): report candidate turn count + sample IDs without writing.
mnemosyne purge-retention --dry-run

# Apply: run the UPDATE tombstone on candidate turns.
mnemosyne purge-retention --apply

# Override the TTL for this invocation.
mnemosyne purge-retention --apply --days 30

# Point at a non-default DB.
mnemosyne purge-retention --dry-run --db-path /path/to/knowledge.db
```

### Cron example

```cron
# Nightly at 03:00: dry-run first (log only), then apply.
0 3 * * * MNEMOSYNE_CHAT_RETENTION_DAYS=90 mnemosyne purge-retention --apply
```

> The purge is tombstone-only. Rows are retained for audit (`retention_purged_at` timestamp + `[retention-purged]` content marker). The default TTL of 90 days is a conservative placeholder; tuning the value to 30 / 180 / 365 days is a deployment-level data-governance decision.

## Key Features

- **Zero API Cost**: Tree-sitter AST parsing (6 languages), local SLMs for NLP
- **Knowledge Compounding**: Wiki-layer accumulates knowledge across extractions
- **Temporal Tracking**: Entity version history with timestamps
- **Session Scopes**: Hierarchical project/topic/session scoping
- **FTS5 Fuzzy Search**: Ranked entity search via SQLite FTS5 BM25
- **Incremental Extraction**: SHA-256 content hash tracking
- **Multi-domain**: Coding, daily life, and legal schemas
- **Protocol-based**: `LanguageExtractor` protocol for extensible language support
- **Production Ready**: mypy strict, ruff clean, 860+ tests, 81%+ coverage
