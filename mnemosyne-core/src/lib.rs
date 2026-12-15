//! Mnemosyne Core - High-performance knowledge graph operations.
//!
//! This module provides PyO3 bindings for fast wiki generation, graph queries,
//! and database operations.

#![cfg(feature = "python")]

#[cfg(feature = "host-sqlite")]
mod code;
#[cfg(feature = "host-sqlite")]
mod documents;
mod graph_common;
#[cfg(feature = "host-sqlite")]
mod graph_read;

use pyo3::prelude::*;

mod auth;
#[cfg(feature = "host-sqlite")]
mod lifecycle;

// Public modules
pub mod types;
pub mod wiki;

// Public graph module with exported types
pub mod graph;
pub use graph::{EntityResult, PathResult, RelationResult};

// Public database module with exported types
pub mod db;
pub use db::{EntityInsert, EntityUpdate, RelationInsert};

/// Mnemosyne Core Python module.
#[pymodule]
fn mnemosyne_core(_py: Python, m: &PyModule) -> PyResult<()> {
    // Older wheels emit file:// links rather than the application's wiki links.
    m.add("WIKI_INDEX_FORMAT", 1)?;
    // Register types
    m.add_class::<types::WikiUpdate>()?;
    m.add_class::<types::EntityData>()?;
    m.add_class::<types::RelationData>()?;
    m.add_class::<types::SourceData>()?;
    m.add_class::<types::SourcePageData>()?;
    m.add_class::<types::IndexOptions>()?;
    m.add_class::<types::EntityQuery>()?;
    m.add_class::<types::RelationQuery>()?;
    m.add_class::<types::GraphStats>()?;
    m.add_class::<types::QueryResult>()?;
    m.add_class::<types::BatchResult>()?;

    // Register graph types
    m.add_class::<graph::EntityResult>()?;
    m.add_class::<graph::RelationResult>()?;
    m.add_class::<graph::PathResult>()?;

    // Register database types
    m.add_class::<db::EntityInsert>()?;
    m.add_class::<db::RelationInsert>()?;
    m.add_class::<db::EntityUpdate>()?;

    // Register wiki functions
    m.add_function(wrap_pyfunction!(wiki::glob_markdown, m)?)?;
    m.add_function(wrap_pyfunction!(wiki::rebuild_index, m)?)?;
    m.add_function(wrap_pyfunction!(wiki::write_entity_page, m)?)?;
    m.add_function(wrap_pyfunction!(wiki::write_source_page, m)?)?;

    // Register graph functions
    m.add_function(wrap_pyfunction!(auth::resolve_grants, m)?)?;
    m.add_function(wrap_pyfunction!(graph::query_entities, m)?)?;
    m.add_function(wrap_pyfunction!(graph::query_relations, m)?)?;
    m.add_function(wrap_pyfunction!(graph::find_path, m)?)?;
    m.add_function(wrap_pyfunction!(graph::get_stats, m)?)?;

    // Register database functions
    #[cfg(feature = "host-sqlite")]
    {
        m.add("LIFECYCLE_FORMAT", 1)?;
        m.add("SQLITE_DRIVER_FORMAT", 1)?;
        m.add("PROJECTION_FORMAT", 3)?;
        m.add("GRAPH_READ_FORMAT", 1)?;
        m.add("LIFECYCLE_WIKI_FORMAT", 1)?;
        m.add("GRAPH_MIGRATION_FORMAT", 1)?;
        m.add("GRAPH_REGISTRY_FORMAT", 1)?;
        m.add("GRAPH_DOCUMENT_FORMAT", 1)?;
        m.add("GRAPH_CODE_FORMAT", 1)?;
        m.add("GRAPH_PROJECT_CODE_FORMAT", 1)?;
        m.add("GRAPH_PROJECT_CACHE_FORMAT", 1)?;
        m.add("GRAPH_PROJECT_WATCH_FORMAT", 1)?;
        m.add_function(wrap_pyfunction!(lifecycle::watch_project, m)?)?;
        m.add_function(wrap_pyfunction!(code::parse_code, m)?)?;
        m.add_function(wrap_pyfunction!(documents::code_snapshot, m)?)?;
        m.add_function(wrap_pyfunction!(documents::document_files, m)?)?;
        m.add_function(wrap_pyfunction!(documents::document_snapshot, m)?)?;
        m.add_function(wrap_pyfunction!(documents::document_chunks, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::markdown_sections, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::index_documents, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::graph_registry, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::backup_graph, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::migrate_graph, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::render_lifecycle_wiki, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::read_graph, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::install_sqlite_driver, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::lifecycle_apply, m)?)?;
        m.add_function(wrap_pyfunction!(lifecycle::write_graph_record, m)?)?;
    }
    m.add_function(wrap_pyfunction!(db::execute_query, m)?)?;
    m.add_function(wrap_pyfunction!(db::batch_insert_entities, m)?)?;
    m.add_function(wrap_pyfunction!(db::batch_insert_relations, m)?)?;
    m.add_function(wrap_pyfunction!(db::batch_update_entities, m)?)?;

    Ok(())
}
