//! Standalone local graph operations. This target does not link the Python extension.
mod mcp;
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
    name = "mnemosyne-native",
    version,
    about = "Read and write a local Mnemosyne graph as JSON, without Python"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve local graph tools over MCP.
    Mcp {
        #[command(subcommand)]
        action: Mcp,
    },
    /// Index local files without a model or network connection.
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
enum Mcp {
    /// Exchange newline-delimited JSON-RPC on stdin and stdout.
    Serve {
        /// Existing graph. Defaults to the local Mnemosyne database.
        #[arg(long)]
        db_path: Option<PathBuf>,
    },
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

#[derive(Subcommand)]
enum IngestCommand {
    /// Watch a registered code project and emit one JSON line per batch.
    Watch(Watch),
    #[command(flatten)]
    Once(Ingest),
}

fn ingest(action: IngestCommand) -> Result<Value> {
    match action {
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
    Ok(if value.get("wiki_error").is_some() {
        ExitCode::FAILURE
    } else if value["error"] == "slack_isolated" {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

fn main() -> ExitCode {
    let command = Cli::parse().command;
    let is_lifecycle = matches!(command, Command::Lifecycle { .. });
    let result = match command {
        Command::Mcp {
            action: Mcp::Serve { db_path },
        } => match mcp::serve(db_path) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(err) => Err(err),
        },
        Command::Ingest { action } => ingest(action),
        Command::Project { db_path, action } => core::project(db_path, action),
        Command::Scope { db_path, action } => core::scope(db_path, action),
        Command::Lifecycle { action } => lifecycle(action),
        Command::Graph { db_path, action } => graph(db_path, action),
    };
    match result.and_then(print_result) {
        Ok(code) => code,
        Err(err) => {
            if is_lifecycle {
                eprintln!(
                    "{}",
                    serde_json::json!({"error":"LifecycleError","message":err.to_string()})
                );
            } else {
                eprintln!("mnemosyne-native: {err}");
            }
            ExitCode::FAILURE
        }
    }
}
