//! Grammars shared by the standalone CLI and the Python extension.
mod bindings;
mod other;
mod python;
pub(crate) mod resolve;

pub(crate) use bindings::{Binding, Bindings};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use tree_sitter::{Node, Parser};

pub(crate) const EXTENSIONS: [&str; 7] = [".py", ".js", ".jsx", ".ts", ".tsx", ".go", ".rs"];
pub(crate) const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Default, Deserialize, Serialize, PartialEq)]
pub(crate) struct Parsed {
    pub entities: Vec<Symbol>,
    pub imports: Vec<Import>,
    pub calls: Vec<Call>,
}

// A label comes from our vocabulary, not the input buffer. A literal &str
// field would make serde derive an implicit borrow from that buffer.
type StaticLabel = &'static str;

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) struct Symbol {
    #[serde(rename = "type", deserialize_with = "label")]
    pub kind: StaticLabel,
    pub name: String,
    #[serde(deserialize_with = "label")]
    pub language: StaticLabel,
    pub line_start: usize,
    pub line_end: usize,
    pub properties: Value,
}

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) struct Import {
    pub module_path: String,
    pub imported_names: Vec<String>,
    pub is_local: bool,
    pub line_number: usize,
}

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) struct Call {
    pub caller_name: String,
    pub callee_name: String,
    pub callee_line: usize,
    #[serde(deserialize_with = "label")]
    pub call_type: StaticLabel,
}

// Keep the small, closed vocabulary static even when loading cached files.
fn label<'de, D: serde::Deserializer<'de>>(d: D) -> Result<StaticLabel, D::Error> {
    #[derive(Deserialize)]
    struct Label<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);
    const LABELS: &[&str] = &[
        "function",
        "class",
        "function_call",
        "method_call",
        "python",
        "javascript",
        "typescript",
        "tsx",
        "go",
        "rust",
    ];
    let value = Label::deserialize(d)?.0;
    LABELS
        .iter()
        .copied()
        .find(|s| *s == value.as_ref())
        .ok_or_else(|| serde::de::Error::unknown_variant(&value, LABELS))
}

fn text<'a>(node: Node<'_>, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or_default()
}

fn field<'a>(node: Node<'_>, key: &str, src: &'a [u8]) -> Option<&'a str> {
    node.child_by_field_name(key).map(|child| text(child, src))
}

fn symbol(
    node: Node<'_>,
    kind: &'static str,
    name: &str,
    language: &'static str,
    properties: Value,
) -> Symbol {
    Symbol {
        kind,
        name: name.to_owned(),
        language,
        properties,
        line_start: node.start_position().row + 1,
        line_end: node.end_position().row + 1,
    }
}

pub(crate) fn language(extension: &str) -> Result<&'static str, &'static str> {
    match extension.to_ascii_lowercase().as_str() {
        "py" => Ok("python"),
        "js" | "jsx" => Ok("javascript"),
        "ts" => Ok("typescript"),
        "tsx" => Ok("tsx"),
        "go" => Ok("go"),
        "rs" => Ok("rust"),
        _ => Err("unsupported code extension"),
    }
}

pub(crate) fn parse(
    language: &'static str,
    src: &[u8],
    extended: bool,
) -> Result<Parsed, &'static str> {
    parse_inner(language, src, extended, None)
}

pub(crate) fn parse_project(
    language: &'static str,
    src: &[u8],
) -> Result<(Parsed, Bindings), &'static str> {
    let mut bindings = Bindings::default();
    let parsed = parse_inner(language, src, true, Some(&mut bindings))?;
    Ok((parsed, bindings))
}

fn parse_inner(
    language: &'static str,
    src: &[u8],
    extended: bool,
    bindings: Option<&mut Bindings>,
) -> Result<Parsed, &'static str> {
    let grammar = match language {
        "python" => tree_sitter_python::LANGUAGE,
        "javascript" => tree_sitter_javascript::LANGUAGE,
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
        "go" => tree_sitter_go::LANGUAGE,
        "rust" => tree_sitter_rust::LANGUAGE,
        _ => return Err("unsupported code language"),
    };
    // Reuse parser scratch space, never a previous file's syntax tree.
    thread_local! { static PARSER: RefCell<Parser> = RefCell::new(Parser::new()); }
    let tree = PARSER.with_borrow_mut(|parser| {
        parser
            .set_language(&grammar.into())
            .map_err(|_| "incompatible Tree-sitter grammar")?;
        parser.parse(src, None).ok_or("Tree-sitter parse failed")
    })?;
    let root = tree.root_node();
    if extended && root.has_error() {
        return Err("Tree-sitter syntax error; not replacing indexed evidence");
    }
    let mut out = Parsed::default();
    if language == "python" {
        python::extract(root, src, extended, &mut out, bindings);
    } else {
        other::extract(root, src, language, extended, &mut out, bindings);
    }
    Ok(out)
}

#[cfg(feature = "host-sqlite")]
#[pyo3::pyfunction]
pub(crate) fn parse_code(
    py: pyo3::Python<'_>,
    extension: &str,
    source: &[u8],
) -> pyo3::PyResult<String> {
    use pyo3::exceptions::PyValueError;
    py.allow_threads(|| {
        let language = language(extension).map_err(PyValueError::new_err)?;
        let parsed = parse(language, source, false).map_err(PyValueError::new_err)?;
        serde_json::to_string(&parsed).map_err(|e| PyValueError::new_err(e.to_string()))
    })
}

#[cfg(feature = "cli")]
pub(crate) fn extract(
    path: &std::path::Path,
    scope: Option<&str>,
    channel: &str,
    excluded: &[std::path::PathBuf],
) -> crate::Result<Value> {
    use crate::documents::{collect_files, read_bytes};
    if channel.trim().is_empty() || channel.trim() == "work-slack" {
        return Err("invalid or isolated code channel".into());
    }
    let mut rows = Vec::new();
    for file in collect_files(path, &EXTENSIONS.map(String::from), excluded, true)? {
        let lang = language(
            file.extension()
                .and_then(|s| s.to_str())
                .ok_or("invalid code path")?,
        )?;
        let bytes = read_bytes(&file, Some(MAX_BYTES))?;
        let path: std::path::PathBuf = file
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        let path = path.to_str().ok_or("path is not UTF-8")?;
        for symbol in parse(lang, &bytes, false)?.entities {
            let mut row = serde_json::to_value(symbol)?;
            row["file_path"] = path.into();
            row["scope_id"] = scope.into();
            row["source_channel"] = channel.into();
            rows.push(row);
        }
    }
    Ok(Value::Array(rows))
}
