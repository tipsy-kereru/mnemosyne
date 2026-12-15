//! Wiki generation module.
//!
//! Provides fast wiki page generation with parallel processing.

use crate::types::{EntityData, IndexOptions, RelationData, SourceData, SourcePageData};
use chrono::Utc;
use pyo3::prelude::*;
use rayon::prelude::*;
use std::fs;
use std::path::{Component, Path};
use walkdir::WalkDir;

#[cfg(test)]
mod tests;

const GENERATED_START: &str = "<!-- MNEMOSYNE:GENERATED:START -->";
const GENERATED_END: &str = "<!-- MNEMOSYNE:GENERATED:END -->";

// ============================================================================
// Public API
// ============================================================================

/// Find all markdown files in a directory.
#[pyfunction]
pub fn glob_markdown(dir_path: &str, recursive: bool) -> PyResult<Vec<String>> {
    let path = Path::new(dir_path);
    if !path.exists() || !path.is_dir() {
        return Ok(Vec::new());
    }

    let mut files = Vec::new();

    if recursive {
        let walker = WalkDir::new(path)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_type().is_file()
                    && e.path().extension().map_or(false, |ext| ext == "md")
            });

        for entry in walker {
            files.push(entry.path().to_string_lossy().into_owned());
        }
    } else {
        // Non-recursive: only immediate children
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path.extension().map_or(false, |ext| ext == "md")
                {
                    files.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }

    Ok(files)
}

/// Generate index.md content.
#[pyfunction]
pub fn rebuild_index(
    wiki_root: &str,
    entity_pages: Vec<String>,
    source_pages: Vec<String>,
    options: &IndexOptions,
) -> PyResult<String> {
    let root = Path::new(wiki_root);
    let mut output = format!(
        "---\npage_type: \"index\"\nupdated_at: {}\n---\n\n# Mnemosyne LLM Wiki Index\n\n\
         {GENERATED_START}\n\n{}\n\nLast updated: {}\n",
        serde_json::json!(&options.updated_at),
        options.editor_guidance.join("\n"),
        options.updated_at,
    );

    for (heading, pages, empty) in [
        ("Entity", entity_pages, "entity"),
        ("Source", source_pages, "source"),
    ] {
        output.push_str(&format!("\n## {heading} pages\n\n"));
        if pages.is_empty() {
            output.push_str(&format!("- _No {empty} pages yet._\n"));
            continue;
        }

        // Preserve caller order. Only inspect the explicitly selected wiki pages.
        let links: Vec<_> = Python::with_gil(|py| {
            py.allow_threads(|| {
                pages.par_iter().map(|page| index_link(root, Path::new(page))).collect()
            })
        });
        for link in links {
            let (path, title) = link?;
            let title = match title {
                Some(title) => title,
                // Match Python's Unicode title casing for pages without a heading.
                None => {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    let name = stem.replace('-', " ");
                    Python::with_gil(|py| {
                        pyo3::types::PyString::new(py, &name)
                            .call_method0("title")?
                            .extract::<String>()
                    })?
                }
            };
            let target = path.with_extension("").to_string_lossy().replace('\\', "/");
            output.push_str(&format!("- [[{target}|{title}]]\n"));
        }
    }

    output.push_str("\n## Maintenance\n\n");
    output.push_str(if options.include_log_link {
        "- [[log]] records ingest chronology.\n"
    } else {
        "- Log page is created on first ingest event.\n"
    });
    output.push_str("- Knowledge graph queries remain available through `mnemosyne query`.\n");
    output.push_str("- Raw sources remain outside this wiki and should be treated as source of truth.\n\n");
    output.push_str(GENERATED_END);
    output.push('\n');
    Ok(output)
}

fn index_link<'a>(root: &Path, page: &'a Path) -> PyResult<(&'a Path, Option<String>)> {
    let relative = page.strip_prefix(root).unwrap_or(page);
    if relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(pyo3::exceptions::PyValueError::new_err("invalid wiki page path"));
    }
    let Ok(bytes) = fs::read(root.join(relative)) else {
        return Ok((relative, None));
    };
    let content = std::str::from_utf8(&bytes).map_err(|err| {
        Python::with_gil(|py| {
            pyo3::exceptions::PyUnicodeDecodeError::new_utf8(py, &bytes, err)
                .map_or_else(|err| err, PyErr::from)
        })
    })?;
    let mut metadata = false;
    // Match str.splitlines(); empty segments in CRLF pairs cannot be headings.
    for line in content.split(['\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}']) {
        if line == "---" {
            metadata = !metadata;
        } else if !metadata {
            if let Some(title) = line.strip_prefix("# ") {
                let title = title.trim_matches(|c: char| c.is_whitespace() || c == '\x1f');
                return Ok((relative, Some(title.to_owned())));
            }
        }
    }
    Ok((relative, None))
}

/// Write a single entity wiki page.
#[pyfunction]
pub fn write_entity_page(
    wiki_root: &str,
    entity: &EntityData,
    relations: Vec<RelationData>,
    sources: Vec<SourceData>,
) -> PyResult<String> {
    let wiki_path = entity_page_path(wiki_root, &entity.entity_type, &entity.label);
    let wiki_path_buf = Path::new(&wiki_path);

    // Create parent directory if needed
    if let Some(parent) = wiki_path_buf.parent() {
        fs::create_dir_all(parent)?;
    }

    // Build page content
    let mut content = String::new();

    // Frontmatter
    content.push_str(&format!(
        "---\npage_type: entity\nentity_id: {}\nentity_type: {}\nlabel: {}\nscope_id: {}\nsource_channel: {}\nupdated_at: {}\n---\n\n",
        entity.id,
        entity.entity_type,
        entity.label,
        entity.scope_id,
        entity.source_channel,
        Utc::now().to_rfc3339()
    ));

    // Title
    content.push_str(&format!("# {}\n\n", entity.label));

    // Generated section
    content.push_str(GENERATED_START);
    content.push_str("\n\n");

    // Type badge
    content.push_str(&format!("**Type**: `{}`\n\n", entity.entity_type));

    // Sources section
    content.push_str("## Sources\n\n");
    if sources.is_empty() {
        content.push_str("- _No sources._\n");
    } else {
        for source in &sources {
            content.push_str(&format!("- {} ({})\n", source.source_id, source.source_file));
        }
    }
    content.push_str("\n");

    // Relations section
    content.push_str("## Relations\n\n");
    if relations.is_empty() {
        content.push_str("- _No relations._\n");
    } else {
        for rel in &relations {
            content.push_str(&format!(
                "- {} → {} → {}\n",
                rel.source, rel.relation, rel.target
            ));
        }
    }
    content.push_str("\n");

    // Properties section (if any)
    if let Ok(props) = serde_json::from_str::<serde_json::Value>(&entity.properties) {
        if props.as_object().map_or(false, |o| !o.is_empty()) {
            content.push_str("## Properties\n\n");
            content.push_str("```json\n");
            content.push_str(&serde_json::to_string_pretty(&props).unwrap_or_default());
            content.push_str("\n```\n\n");
        }
    }

    content.push_str(GENERATED_END);
    write_page(&wiki_path, content)?;

    Ok(wiki_path)
}

/// Write a single source page.
#[pyfunction]
pub fn write_source_page(
    wiki_root: &str,
    source: &SourcePageData,
    entities: Vec<EntityData>,
    relations: Vec<RelationData>,
) -> PyResult<String> {
    let wiki_path = source_page_path(wiki_root, &source.domain, &source.source);
    let wiki_path_buf = Path::new(&wiki_path);

    // Create parent directory if needed
    if let Some(parent) = wiki_path_buf.parent() {
        fs::create_dir_all(parent)?;
    }

    // Build page content
    let mut content = String::new();

    // Frontmatter
    content.push_str(&format!(
        "---\npage_type: source\ndomain: {}\nsource_id: {}\nsource: {}\noriginal_source: {}\nraw_path: {}\ncontent_hash: {}\nscope_id: {}\nsource_channel: {}\nupdated_at: {}\n---\n\n",
        source.domain,
        source.source,
        source.source,
        source.original_source,
        source.raw_path,
        source.content_hash,
        source.scope_id,
        source.source_channel,
        Utc::now().to_rfc3339()
    ));

    // Title
    let title = source
        .source
        .split('/')
        .last()
        .unwrap_or(&source.source)
        .to_string();
    content.push_str(&format!("# {}\n\n", title));

    // Generated section
    content.push_str(GENERATED_START);
    content.push_str("\n\n");

    // Metadata
    content.push_str("## Metadata\n\n");
    content.push_str(&format!("- **Domain**: {}\n", source.domain));
    content.push_str(&format!("- **Source ID**: `{}`\n", source.source));
    content.push_str(&format!("- **Original source**: `{}`\n", source.original_source));
    if !source.raw_path.is_empty() {
        content.push_str(&format!("- **Raw path**: `{}`\n", source.raw_path));
    }
    if !source.content_hash.is_empty() {
        content.push_str(&format!("- **Content hash**: `{}`\n", source.content_hash));
    }
    content.push_str(&format!("- **Scope**: {}\n", source.scope_id));
    content.push_str(&format!("- **Source channel**: {}\n\n", source.source_channel));

    // Extracted entities
    content.push_str("## Extracted entities\n\n");
    if entities.is_empty() {
        content.push_str("- _No entities extracted._\n");
    } else {
        for entity in &entities {
            content.push_str(&format!(
                "- {} — `{}`\n",
                entity.label, entity.entity_type
            ));
        }
    }
    content.push_str("\n");

    // Extracted relations
    content.push_str("## Extracted relations\n\n");
    if relations.is_empty() {
        content.push_str("- _No relations extracted._\n");
    } else {
        for rel in &relations {
            content.push_str(&format!(
                "- {} → {} → {}\n",
                rel.source, rel.relation, rel.target
            ));
        }
    }
    content.push_str("\n");

    // Source excerpt placeholder
    content.push_str("## Source excerpt\n\n");
    content.push_str("_Omitted by default. Use `--wiki-excerpts` to opt in._\n\n");

    content.push_str(GENERATED_END);
    write_page(&wiki_path, content)?;

    Ok(wiki_path)
}

// ============================================================================
// Helper Functions
// ============================================================================

fn entity_page_path(wiki_root: &str, entity_type: &str, label: &str) -> String {
    let sanitized_label = sanitize_filename(label);
    Path::new(wiki_root)
        .join("entities")
        .join(sanitize_type(entity_type))
        .join(format!("{}.md", sanitized_label))
        .to_string_lossy()
        .into_owned()
}

fn source_page_path(wiki_root: &str, domain: &str, source: &str) -> String {
    let sanitized_source = sanitize_filename(source);
    Path::new(wiki_root)
        .join("sources")
        .join(domain)
        .join(format!("{}.md", sanitized_source))
        .to_string_lossy()
        .into_owned()
}

pub fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn sanitize_type(t: &str) -> String {
    t.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            c
        } else {
            '_'
        })
        .collect()
}

fn write_page(path: &str, mut content: String) -> std::io::Result<()> {
    match fs::read_to_string(path) {
        Ok(previous) => {
            let suffix = previous.split_once(GENERATED_START)
                .and_then(|(_, body)| body.split_once(GENERATED_END))
                .ok_or_else(|| std::io::Error::new(
                    std::io::ErrorKind::InvalidData, "refusing to overwrite an unmanaged wiki page",
                ))?.1;
            content.push_str(suffix);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => content.push_str("\n\n## Notes\n\n"),
        Err(e) => return Err(e),
    }
    write_atomic(path, &content)
}

fn write_atomic(path: &str, content: &str) -> std::io::Result<()> {
    let path_buf = Path::new(path);
    let temp_path = path_buf.with_extension("tmp");

    fs::write(&temp_path, content)?;
    fs::rename(&temp_path, path_buf)?;

    Ok(())
}
