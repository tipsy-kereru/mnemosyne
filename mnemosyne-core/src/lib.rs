//! Rust graph, lifecycle and local indexing services shared by native clients.
//! The optional host-sqlite build runs inside Python's SQLite connection instead.
mod code;
mod documents;
mod graph_common;
mod graph_read;
mod lifecycle;

#[cfg(not(feature = "host-sqlite"))]
mod query;
#[cfg(not(feature = "host-sqlite"))]
mod service;
#[cfg(not(feature = "host-sqlite"))]
use graph_common::resolved_name;
#[cfg(not(feature = "host-sqlite"))]
use service::read_graph;

#[cfg(all(feature = "cli", not(feature = "host-sqlite")))]
pub use documents::system_ancestor;
#[cfg(all(feature = "cli", not(feature = "host-sqlite")))]
pub use lifecycle::tools::operations::{obsidian, retention, Obsidian, Retention};
#[cfg(not(feature = "host-sqlite"))]
pub use lifecycle::{
    native::{apply, backup, ingest, init, migrate, parse_request, rebuild, status, write, Ingest},
    registry_cli::{project, scope, Project, Scope},
    tools::GraphTools,
    ScanOptions, Watch,
};
#[cfg(not(feature = "host-sqlite"))]
pub use service::{query, stats};

pub use lifecycle::markdown_sections;
pub type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

#[cfg(feature = "python")]
mod auth;
#[cfg(feature = "python")]
pub mod graph;
#[cfg(feature = "python")]
mod python;
#[cfg(feature = "python")]
pub mod types;
#[cfg(feature = "python")]
pub mod wiki;
#[cfg(feature = "python")]
pub use graph::{EntityResult, PathResult, RelationResult};
#[cfg(feature = "python")]
pub mod db;
#[cfg(feature = "python")]
pub use db::{EntityInsert, EntityUpdate, RelationInsert};
