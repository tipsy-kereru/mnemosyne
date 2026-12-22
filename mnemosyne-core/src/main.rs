//! Standalone local graph operations. This target does not link the Python extension.
mod admin;
mod http;
mod mcp;
mod upgrade;
use clap::{Parser, Subcommand};
use mnemosyne_core::{self as core, Ingest, Project, Result, Scope, Watch};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    name = "mnemosyne",
    version,
    about = "Read and write a local Mnemosyne graph as JSON, without Python"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the MIT license.
    License,
    /// Run a local HTTP API.
    #[command(subcommand)]
    Serve(Serve),
    /// Manage local settings, agent skills and hooks.
    #[command(subcommand)]
    Config(admin::Config),
    /// Inspect or tombstone expired conversation content.
    #[command(subcommand)]
    Retention(core::Retention),
    /// Synchronize local knowledge sources.
    #[command(subcommand)]
    Sync(Sync),
    /// Verify and install a newer Rust release.
    Upgrade(upgrade::Options),
    /// Serve local graph tools over MCP.
    Mcp {
        #[command(subcommand)]
        action: Mcp,
    },
    /// Ask a question without writing to the graph.
    Ask {
        question: String,
        #[arg(long)]
        db_path: Option<PathBuf>,
        #[command(flatten)]
        options: QuestionOptions,
    },
    /// Save one conversation turn, optionally resuming a session.
    Chat {
        message: String,
        #[arg(long)]
        db_path: PathBuf,
        #[arg(long)]
        session_id: Option<String>,
        #[command(flatten)]
        options: QuestionOptions,
    },
    /// Inspect or publish generated Markdown.
    Wiki {
        #[command(subcommand)]
        action: Wiki,
    },
    /// Ingest sources, extract knowledge, or index local files.
    Ingest {
        #[command(subcommand)]
        action: IngestCommand,
    },
    /// Register or inspect local projects.
    Project {
        /// Required for writes. Reads default to the local graph.
        #[arg(long, global = true)]
        db_path: Option<PathBuf>,
        #[command(subcommand)]
        action: Project,
    },
    /// Manage project, topic and session scopes.
    Scope {
        /// Required for writes. Reads default to the local graph.
        #[arg(long, global = true)]
        db_path: Option<PathBuf>,
        #[command(subcommand)]
        action: Scope,
    },
    /// Apply source evidence and approved changes, or inspect operator history.
    Lifecycle {
        #[command(subcommand)]
        action: Lifecycle,
    },
    /// Query, initialize or write a local SQLite knowledge graph.
    Graph {
        /// Required for init, write, backup and migrate. Reads default to ~/mnemosyne/graph/knowledge.db.
        #[arg(long, global = true)]
        db_path: Option<PathBuf>,
        #[command(subcommand)]
        action: Graph,
    },
}

#[derive(Subcommand)]
enum Serve {
    /// Serve /api/v1 on a loopback address.
    Start(http::Start),
}

#[derive(Subcommand)]
enum Sync {
    /// Import an Obsidian vault without calling a model.
    Obsidian(core::Obsidian),
}

#[derive(Subcommand)]
enum Mcp {
    /// Print or explicitly apply a client configuration.
    Install(admin::Install),
    /// Exchange newline-delimited JSON-RPC on stdin and stdout.
    Serve {
        /// Existing graph. Defaults to the local Mnemosyne database.
        #[arg(long)]
        db_path: Option<PathBuf>,
        /// Trusted answer model for ask/chat only, not chosen by MCP clients.
        #[arg(long)]
        model_command: Option<PathBuf>,
    },
}

#[derive(clap::Args, serde::Serialize)]
struct QuestionOptions {
    #[arg(long)]
    scope_id: Option<String>,
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    source_channel: Option<String>,
    /// Trusted executable accepting a JSON question and evidence on stdin.
    #[arg(long)]
    #[serde(skip)]
    model_command: Option<PathBuf>,
}

impl QuestionOptions {
    fn run(
        self,
        graph: core::GraphTools,
        tool: &str,
        key: &str,
        input: String,
        session: Option<String>,
    ) -> Result<Value> {
        let mut args = serde_json::to_value(&self)?;
        args.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        args[key] = input.into();
        if let Some(id) = session {
            args["session_id"] = id.into();
        }
        graph.with_answer_model(self.model_command).call(tool, args)
    }
}

#[derive(Subcommand)]
enum Graph {
    /// Create a new graph at --db-path. Never overwrite an existing file.
    Init,
    /// Make a verified SQLite backup beside an existing graph, including committed WAL data.
    Backup,
    /// Back up and upgrade a pre-lifecycle graph. Never create a missing database.
    Migrate,
    /// Create or update one unmanaged entity or relation. JSON file or - for stdin.
    Write { request: PathBuf },
    /// Run entity:TYPE[NAME], relation:TYPE, path:FROM,TO, search:TERM or scope:NAME.
    Query {
        #[arg(required_unless_present_any = ["query", "stats"])]
        expression: Option<String>,
        /// Alternative to the positional query expression.
        #[arg(long)]
        query: Option<String>,
        /// Show graph statistics instead of running the query.
        #[arg(long)]
        stats: bool,
        /// Select a project by name instead of detecting it from the working directory.
        #[arg(long)]
        project: Option<String>,
        /// Disable automatic project selection. Explicit @ modifiers still apply.
        #[arg(long, conflicts_with = "project")]
        global: bool,
    },
    /// Search visible entity names and properties.
    Search { term: String },
    /// Count visible entities, relations, scopes and weakly connected components.
    Stats,
    /// Find a directed shortest path between two entity names.
    Path { from: String, to: String },
}

#[derive(Subcommand)]
enum Lifecycle {
    /// Apply a v1 JSON request from a file, or - for stdin.
    Apply {
        request: PathBuf,
        #[arg(long)]
        db_path: PathBuf,
        /// Publish the wiki after committing the graph. Retry publication with rebuild.
        #[arg(long)]
        wiki_root: Option<PathBuf>,
    },
    /// Publish the current visible graph as a single atomic wiki index.
    Rebuild {
        #[arg(long)]
        db_path: PathBuf,
        #[arg(long)]
        wiki_root: PathBuf,
    },
    /// Read generation and pending wiki publication state.
    Status {
        #[arg(long)]
        db_path: PathBuf,
    },
    /// Inspect source, entity or relation history, including withdrawn evidence.
    Inspect {
        target_kind: String,
        target_id: String,
        #[arg(long)]
        db_path: PathBuf,
    },
}

#[derive(clap::Args, serde::Serialize)]
struct Options {
    #[arg(long,default_value="daily",value_parser=["daily","coding","legal"])]
    domain: String,
    #[arg(long)]
    scope_id: Option<String>,
    #[arg(long)]
    project: Option<String>,
    #[arg(long, default_value = "cli")]
    source_channel: String,
    #[arg(long)]
    exclude: Vec<PathBuf>,
    #[arg(long)]
    dry_run: bool,
    /// Trusted executable receiving JSON on stdin. Never selected by MCP.
    #[arg(long)]
    #[serde(skip)]
    model_command: Option<String>,
}

#[derive(clap::Args, serde::Serialize)]
struct Publish {
    #[arg(long)]
    raw_root: Option<PathBuf>,
    #[arg(long)]
    wiki_root: Option<PathBuf>,
    #[arg(long, requires = "wiki_root")]
    wiki_excerpts: bool,
    #[arg(long, conflicts_with = "wiki_root")]
    no_wiki: bool,
}

#[derive(clap::Args, serde::Serialize)]
struct WikiOptions {
    #[arg(long)]
    db_path: PathBuf,
    #[arg(long)]
    wiki_root: Option<PathBuf>,
    #[arg(long, default_value_t = 10)]
    lock_timeout: u64,
    #[arg(long,default_value="json",value_parser=["json"])]
    format: String,
}

#[derive(Subcommand, serde::Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
enum Wiki {
    Status(WikiOptions),
    Doctor {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        #[arg(long)]
        strict: bool,
    },
    Lint {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        #[arg(long)]
        strict: bool,
    },
    Rebuild {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        #[arg(long)]
        dry_run: bool,
    },
    Prune {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        #[arg(long)]
        apply_tombstones: bool,
    },
    /// List graph conflicts, excluding resolved items unless --all.
    Contradictions {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        #[arg(long)]
        all: bool,
    },
    /// Review one conflict without deleting evidence.
    Resolve {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        conflict_id: String,
        #[arg(long, value_parser=["unresolved","accepted_existing","accepted_incoming","superseded","ambiguous"])]
        resolution: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        reviewer: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Find local semantic review candidates.
    SemanticContradictions {
        #[command(flatten)]
        #[serde(flatten)]
        options: WikiOptions,
        #[arg(long)]
        write: bool,
        #[arg(long)]
        include_raw_excerpts: bool,
    },
}

fn wiki(action: Wiki) -> Result<Value> {
    let mut args = serde_json::to_value(action)?;
    if args["wiki_root"].is_null() {
        args["wiki_root"] = serde_json::to_value(admin::setting("wiki.default_root")?)?;
    }
    let path = Some(PathBuf::from(
        args["db_path"].as_str().ok_or("missing db_path")?,
    ));
    let name = args["action"].as_str().unwrap();
    let graph = if matches!(name, "resolve" | "rebuild") && args["dry_run"] != true {
        core::GraphTools::open(path)?
    } else {
        core::GraphTools::read_only(path)?
    };
    graph.wiki(name, &args)
}

#[derive(Subcommand)]
enum IngestCommand {
    /// Ingest a file, directory, URL or inline text.
    Add {
        #[arg(long)]
        db_path: PathBuf,
        #[arg(required_unless_present = "text", conflicts_with = "text")]
        target: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        text: Option<String>,
        #[command(flatten)]
        options: Options,
        #[command(flatten)]
        publish: Publish,
    },
    /// Scan new or changed files, optionally pruning missing cache keys.
    Update {
        #[arg(long)]
        db_path: PathBuf,
        path: Option<PathBuf>,
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        stats: bool,
        #[command(flatten)]
        options: Options,
        #[command(flatten)]
        publish: Publish,
    },
    /// Without --db-path, print code declarations only.
    Extract {
        path: PathBuf,
        #[arg(long)]
        db_path: Option<PathBuf>,
        #[arg(long, requires = "db_path")]
        incremental: bool,
        #[command(flatten)]
        options: Options,
    },
    /// Watch a registered code project and emit one JSON line per batch.
    Watch(Watch),
    #[command(flatten)]
    Once(Ingest),
}

fn ingest(action: IngestCommand) -> Result<Value> {
    let run = |action: &str, path: PathBuf, options: Options, mut args: Value| {
        args.as_object_mut()
            .unwrap()
            .append(serde_json::to_value(&options)?.as_object_mut().unwrap());
        core::GraphTools::open(Some(path))?.ingest(action, args, options.model_command.as_deref())
    };
    match action {
        IngestCommand::Add {
            db_path,
            target,
            text,
            options,
            publish,
        } => {
            let mut args = serde_json::to_value(publish)?;
            args["target"] = target.into();
            args["text"] = text.into();
            run("add", db_path, options, args)
        }
        IngestCommand::Update {
            db_path,
            path,
            prune,
            stats,
            options,
            publish,
        } => {
            let mut args = serde_json::to_value(publish)?;
            args["path"] = serde_json::to_value(path)?;
            args["prune"] = prune.into();
            args["stats"] = stats.into();
            run("update", db_path, options, args)
        }
        IngestCommand::Extract {
            path,
            db_path: Some(db),
            incremental,
            options,
        } => run(
            "extract",
            db,
            options,
            serde_json::json!({"source":path,"incremental":incremental}),
        ),
        IngestCommand::Extract {
            path,
            db_path: None,
            options,
            ..
        } => {
            if options.model_command.is_some() || options.project.is_some() || options.dry_run {
                return Err("graph extraction requires --db-path".into());
            }
            core::ingest(Ingest::Extract {
                path,
                scope_id: options.scope_id,
                source_channel: options.source_channel,
                exclude: options.exclude,
            })
        }
        IngestCommand::Once(action) => core::ingest(action),
        IngestCommand::Watch(options) => {
            let mut out = io::stdout().lock();
            options.run(|line| {
                writeln!(out, "{line}")?;
                out.flush()
            })
        }
    }
}

fn request(path: &Path) -> Result<Value> {
    let raw = if path == Path::new("-") {
        let mut raw = String::new();
        io::stdin().read_to_string(&mut raw)?;
        raw
    } else {
        fs::read_to_string(path)?
    };
    core::parse_request(&raw)
}

fn lifecycle(action: Lifecycle) -> Result<Value> {
    match action {
        Lifecycle::Apply {
            db_path,
            request: input,
            wiki_root,
        } => core::apply(&db_path, request(&input)?, wiki_root.as_deref()),
        Lifecycle::Rebuild { db_path, wiki_root } => core::rebuild(&db_path, &wiki_root),
        Lifecycle::Status { db_path } => core::status(&db_path, None),
        Lifecycle::Inspect {
            db_path,
            target_kind,
            target_id,
        } => core::status(&db_path, Some((&target_kind, &target_id))),
    }
}

fn graph(db_path: Option<PathBuf>, action: Graph) -> Result<Value> {
    match action {
        Graph::Init => core::init(db_path.as_deref().ok_or("graph init requires --db-path")?),
        Graph::Backup => core::backup(
            db_path
                .as_deref()
                .ok_or("graph backup requires --db-path")?,
        ),
        Graph::Migrate => core::migrate(
            db_path
                .as_deref()
                .ok_or("graph migrate requires --db-path")?,
        ),
        Graph::Write { request } => core::write(
            db_path.as_deref().ok_or("graph write requires --db-path")?,
            self::request(&request)?,
        ),
        Graph::Stats | Graph::Query { stats: true, .. } => core::stats(db_path),
        Graph::Query {
            expression,
            query,
            project,
            global,
            ..
        } => {
            let text = expression.or(query).ok_or("expected a query expression")?;
            core::query(db_path, &text, project, !global)
        }
        Graph::Search { term } => core::query(db_path, &format!("search:{term}"), None, false),
        Graph::Path { from, to } => core::query(db_path, &format!("path:{from},{to}"), None, false),
    }
}

fn print_result(value: Value) -> Result<ExitCode> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer_pretty(&mut out, &value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(
        if value.get("wiki_error").is_some() || value["ok"] == false {
            ExitCode::FAILURE
        } else if value["error"] == "slack_isolated" {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        },
    )
}

fn configured(path: Option<PathBuf>) -> Result<Option<PathBuf>> {
    match path {
        Some(_) => Ok(path),
        None => admin::setting("graph.db_path"),
    }
}

fn dispatch(command: Command) -> Result<ExitCode> {
    let result = match command {
        Command::License => {
            io::stdout().write_all(include_bytes!("../LICENSE"))?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Config(action) => admin::config(action),
        Command::Upgrade(options) => upgrade::run(options),
        Command::Retention(mut action) => {
            let (core::Retention::Status(o) | core::Retention::Purge(o)) = &mut action;
            o.db_path = configured(o.db_path.take())?;
            core::retention(action)
        }
        Command::Sync(Sync::Obsidian(options)) => {
            let quiet = options.quiet;
            let value = core::obsidian(options)?;
            if quiet && value["ok"] != false {
                return Ok(ExitCode::SUCCESS);
            }
            Ok(value)
        }
        Command::Serve(Serve::Start(mut options)) => {
            options.db_path = configured(options.db_path)?;
            http::serve(options)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Mcp {
            action: Mcp::Install(options),
        } => admin::install(options),
        Command::Mcp {
            action:
                Mcp::Serve {
                    db_path,
                    model_command,
                },
        } => {
            mcp::serve(configured(db_path)?, model_command)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Ask {
            question,
            db_path,
            options,
        } => core::GraphTools::read_only(configured(db_path)?)
            .and_then(|graph| options.run(graph, "mnemosyne_ask", "question", question, None)),
        Command::Chat {
            message,
            db_path,
            session_id,
            options,
        } => core::GraphTools::open(Some(db_path))
            .and_then(|graph| options.run(graph, "mnemosyne_chat", "message", message, session_id)),
        Command::Ingest { action } => ingest(action),
        Command::Wiki { action } => wiki(action),
        Command::Project { db_path, action } => {
            let path = if matches!(action, Project::List | Project::Show { .. }) {
                configured(db_path)?
            } else {
                db_path
            };
            core::project(path, action)
        }
        Command::Scope { db_path, action } => {
            let path = if matches!(action, Scope::Create { .. } | Scope::Delete { .. }) {
                db_path
            } else {
                configured(db_path)?
            };
            core::scope(path, action)
        }
        Command::Lifecycle { action } => lifecycle(action),
        Command::Graph { db_path, action } => {
            let path = if matches!(
                action,
                Graph::Init | Graph::Backup | Graph::Migrate | Graph::Write { .. }
            ) {
                db_path
            } else {
                configured(db_path)?
            };
            graph(path, action)
        }
    };
    print_result(result?)
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    let is_lifecycle = matches!(command, Command::Lifecycle { .. });
    match dispatch(command) {
        Ok(code) => code,
        Err(err) => {
            if is_lifecycle {
                eprintln!(
                    "{}",
                    serde_json::json!({"error":"LifecycleError","message":err.to_string()})
                );
            } else {
                eprintln!("mnemosyne: {err}");
            }
            ExitCode::FAILURE
        }
    }
}
