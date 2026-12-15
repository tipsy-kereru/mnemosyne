//! Standalone local graph operations. This target does not link the Python extension.
mod code;
mod documents;
mod graph_common;
mod graph_read;
mod lifecycle;
mod query;

use clap::{Parser, Subcommand};
use graph_common::resolved_name;
use lifecycle::{native, registry_cli};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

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
    /// Index local files without a model or network connection.
    Ingest {
        #[command(subcommand)]
        action: native::Ingest,
    },
    /// Register or inspect local projects.
    Project {
        /// Required for writes. Reads default to the local graph.
        #[arg(long, global = true)]
        db_path: Option<PathBuf>,
        #[command(subcommand)]
        action: registry_cli::Project,
    },
    /// Manage project, topic and session scopes.
    Scope {
        /// Required for writes. Reads default to the local graph.
        #[arg(long, global = true)]
        db_path: Option<PathBuf>,
        #[command(subcommand)]
        action: registry_cli::Scope,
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

fn default_db() -> Result<PathBuf> {
    let home = env::home_dir().ok_or("no home directory; specify --db-path")?;
    let current = home.join("mnemosyne/graph/knowledge.db");
    let legacy = home.join("agent-memory/mnemosyne/graph/knowledge.db");
    Ok(if !current.try_exists()? && legacy.try_exists()? {
        legacy
    } else {
        current
    })
}

fn read_graph(
    db_path: Option<PathBuf>,
    work: impl FnOnce(&Connection) -> Result<Value>,
) -> Result<Value> {
    let path = match db_path {
        Some(path) => path,
        None => default_db()?,
    };
    if !path.is_file() {
        return Err(format!("expected an existing graph database: {}", path.display()).into());
    }
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Scope resolution, traversal and stats must see the same commit.
    let tx = db.transaction()?;
    work(&tx)
}

fn graph(db_path: Option<PathBuf>, action: Graph) -> Result<Value> {
    match action {
        Graph::Init => native::init(db_path.as_deref().ok_or("graph init requires --db-path")?),
        Graph::Backup => native::backup(
            db_path
                .as_deref()
                .ok_or("graph backup requires --db-path")?,
        ),
        Graph::Migrate => native::migrate(
            db_path
                .as_deref()
                .ok_or("graph migrate requires --db-path")?,
        ),
        Graph::Write { request } => native::write(
            db_path.as_deref().ok_or("graph write requires --db-path")?,
            &request,
        ),
        Graph::Stats | Graph::Query { stats: true, .. } => read_graph(db_path, query::stats),
        Graph::Query {
            expression,
            query,
            project,
            global,
            ..
        } => {
            let text = expression.or(query).ok_or("expected a query expression")?;
            read_graph(db_path, |tx| query::execute(tx, &text, project, !global))
        }
        Graph::Search { term } => read_graph(db_path, |tx| {
            query::execute(tx, &format!("search:{term}"), None, false)
        }),
        Graph::Path { from, to } => read_graph(db_path, |tx| {
            query::execute(tx, &format!("path:{from},{to}"), None, false)
        }),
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
    let lifecycle = matches!(command, Command::Lifecycle { .. });
    let result = match command {
        Command::Ingest { action } => native::ingest(action),
        Command::Project { db_path, action } => registry_cli::project(db_path, action),
        Command::Scope { db_path, action } => registry_cli::scope(db_path, action),
        Command::Lifecycle { action } => native::lifecycle(action),
        Command::Graph { db_path, action } => graph(db_path, action),
    };
    match result.and_then(print_result) {
        Ok(code) => code,
        Err(err) => {
            if lifecycle {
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
