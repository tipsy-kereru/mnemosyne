//! Grammars shared by the standalone CLI and the Python extension.
mod bindings;
mod other;
mod python;
pub(crate) mod resolve;

pub(crate) use bindings::{Binding, Bindings};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use tree_sitter::{InputEdit, Node, Parser, Point, Tree};

pub(crate) const EXTENSIONS: [&str; 7] = [".py", ".js", ".jsx", ".ts", ".tsx", ".go", ".rs"];
pub(crate) const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
pub(crate) struct Parsed {
    pub entities: Vec<Symbol>,
    pub imports: Vec<Import>,
    pub calls: Vec<Call>,
}

// A label comes from our vocabulary, not the input buffer. A literal &str
// field would make serde derive an implicit borrow from that buffer.
type StaticLabel = &'static str;

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub(crate) struct Symbol {
    #[serde(rename = "type", deserialize_with = "label")]
    pub kind: StaticLabel,
    pub name: String,
    #[serde(deserialize_with = "label")]
    pub language: StaticLabel,
    pub line_start: usize,
    pub line_end: usize,
    pub properties: Properties,
}

// Checkpoint keys stay in lexical order. Only standalone extraction needs
// the open-ended map of signatures, docstrings and language-specific fields.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
pub(crate) struct Properties {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complexity: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decorators: Option<Vec<String>>,
    extraction_method: Method,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_async: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Box<str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<Box<str>>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
enum Method {
    #[default]
    #[serde(rename = "tree-sitter")]
    TreeSitter,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub(crate) struct Import {
    pub module_path: String,
    pub imported_names: Vec<String>,
    pub is_local: bool,
    pub line_number: usize,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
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
    properties: Properties,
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
    let tree = syntax_tree(language, src, None)?;
    extract_tree(language, src, &tree, extended, None, None)
}

pub(crate) fn parse_project(
    language: &'static str,
    src: &[u8],
) -> Result<(Parsed, Bindings), &'static str> {
    let tree = syntax_tree(language, src, None)?;
    project_facts(language, src, &tree, None)
}

fn project_facts(
    language: &'static str,
    src: &[u8],
    tree: &Tree,
    reuse: Option<python::Reuse<'_>>,
) -> Result<(Parsed, Bindings), &'static str> {
    let mut bindings = Bindings::default();
    let mut parsed = extract_tree(language, src, tree, true, Some(&mut bindings), reuse)?;
    // Thousands of per-file vectors survive until the project has been linked.
    parsed.entities.shrink_to_fit();
    parsed.calls.shrink_to_fit();
    parsed.imports.shrink_to_fit();
    bindings.imports.shrink_to_fit();
    bindings.exports.shrink_to_fit();
    Ok((parsed, bindings))
}

// Only the active edit set lives in memory. Trees and source never enter SQLite.
#[derive(Default)]
pub(crate) struct SyntaxCache(std::sync::Mutex<std::collections::VecDeque<ProjectTree>>);

// Dense expressions can produce far more tree storage per byte than prose or comments.
const MAX_CACHED_NODES: usize = 64 * 1024;

struct ProjectTree {
    path: std::path::PathBuf,
    source: Vec<u8>,
    tree: Tree,
    prefix: Option<Box<python::Prefix>>,
    nodes: usize,
    initial: bool,
}

pub(crate) fn seed_size(bytes: usize) -> bool {
    (32 * 1024..=256 * 1024).contains(&bytes)
}

impl SyntaxCache {
    // Tree-sitter shares the immutable nodes. Never transfer facts or link state
    // from the connection into a new subscription.
    pub(crate) fn verified_tree(&self, path: &std::path::Path, bytes: &[u8]) -> Option<Tree> {
        let source = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        self.0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|entry| entry.path == path && entry.source == source)
            .map(|entry| entry.tree.clone())
    }

    pub(crate) fn seed(
        path: std::path::PathBuf,
        language: &'static str,
        mut source: Vec<u8>,
        verified: Option<Tree>,
    ) -> Option<Self> {
        if source.starts_with(b"\xef\xbb\xbf") {
            source.drain(..3);
        }
        let warm = verified.is_some() && language == "python";
        let tree = verified.or_else(|| syntax_tree(language, &source, None).ok())?;
        let nodes = tree.root_node().descendant_count();
        if nodes > MAX_CACHED_NODES || tree.root_node().has_error() {
            return None;
        }
        let prefix = if warm {
            python::Prefix::warm(tree.root_node(), &source)
        } else {
            None
        };
        let entry = ProjectTree {
            path,
            source,
            tree,
            prefix,
            nodes,
            initial: true,
        };
        Some(Self(std::sync::Mutex::new([entry].into())))
    }
}

fn point(bytes: &[u8]) -> Point {
    Point::new(
        bytes.iter().filter(|&&b| b == b'\n').count(),
        bytes.rsplit(|&b| b == b'\n').next().unwrap().len(),
    )
}

fn edit_range(old: &[u8], new: &[u8]) -> InputEdit {
    // One enclosing edit is valid even for coalesced, disjoint changes.
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let start_position = point(&old[..start]);
    let end_position = |changed: &[u8]| {
        let mut end = point(changed);
        if end.row == 0 {
            end.column += start_position.column;
        }
        end.row += start_position.row;
        end
    };
    InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position,
        old_end_position: end_position(&old[start..old_end]),
        new_end_position: end_position(&new[start..new_end]),
    }
}

pub(crate) fn parse_edit(
    cache: &SyntaxCache,
    path: &std::path::Path,
    language: &'static str,
    source: Vec<u8>,
    initial: bool,
) -> Result<(Parsed, Bindings), &'static str> {
    // Only large files compete for the single speculative slot on first import.
    if initial && !seed_size(source.len()) {
        return parse_project(language, &source);
    }
    // Lock only for checkout and return, not while other files are being parsed.
    let mut old = if initial {
        None
    } else {
        let mut entries = cache.0.lock().unwrap();
        entries
            .iter()
            .rposition(|e| e.path == path)
            .and_then(|i| entries.remove(i))
    };
    if source.len() > 256 * 1024 {
        drop(old);
        return parse_project(language, &source);
    }
    let edit = old.as_mut().map(|entry| {
        let edit = edit_range(&entry.source, &source);
        entry.tree.edit(&edit);
        edit.start_byte
    });
    let tree = syntax_tree(language, &source, old.as_ref().map(|entry| &entry.tree))?;
    let nodes = tree.root_node().descendant_count();
    let mut prefix = None;
    let reuse = old
        .as_mut()
        .zip(edit)
        .filter(|(_, start)| {
            language == "python" && nodes <= MAX_CACHED_NODES && *start > python::MIN_PREFIX
        })
        .map(|(entry, start)| {
            prefix = entry
                .prefix
                .take()
                .filter(|p| p.matches(&entry.tree, &tree, start));
            python::Reuse::Edit(start, &mut prefix)
        });
    let previous_path = old.map(|entry| entry.path);
    let facts = project_facts(language, &source, &tree, reuse)?;
    if nodes > MAX_CACHED_NODES {
        return Ok(facts);
    }
    // Drop evicted trees after unlocking: releasing a large tree walks its nodes.
    let mut evicted = Vec::new();
    let _old_seed;
    let mut entries = cache.0.lock().unwrap();
    // Keep the largest eligible source at the eviction end, independent of worker order.
    let seed = entries.front().filter(|e| initial && e.initial);
    if seed.is_some_and(|e| {
        e.source.len() > source.len()
            || (e.source.len() == source.len() && e.path.as_path() <= path)
    }) {
        return Ok(facts);
    }
    let replacing = usize::from(seed.is_some());
    let mut bytes = source.len();
    let mut total_nodes = nodes;
    for entry in entries.iter().skip(replacing) {
        if initial && entry.path == path {
            return Ok(facts);
        }
        bytes += entry.source.len();
        total_nodes += entry.nodes;
    }
    while entries.len() - replacing >= 32 || bytes > 512 * 1024 || total_nodes > MAX_CACHED_NODES {
        if initial {
            return Ok(facts);
        }
        let entry = entries.pop_front().unwrap();
        bytes -= entry.source.len();
        total_nodes -= entry.nodes;
        evicted.push(entry);
    }
    let entry = ProjectTree {
        path: previous_path.unwrap_or_else(|| path.to_owned()),
        source,
        tree,
        prefix,
        nodes,
        initial,
    };
    if initial {
        if replacing != 0 {
            _old_seed = entries.pop_front();
        }
        entries.push_front(entry);
    } else {
        entries.push_back(entry);
    }
    Ok(facts)
}

fn syntax_tree(
    language: &'static str,
    src: &[u8],
    previous: Option<&Tree>,
) -> Result<Tree, &'static str> {
    let grammar = match language {
        "python" => tree_sitter_python::LANGUAGE,
        "javascript" => tree_sitter_javascript::LANGUAGE,
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
        "go" => tree_sitter_go::LANGUAGE,
        "rust" => tree_sitter_rust::LANGUAGE,
        _ => return Err("unsupported code language"),
    };
    thread_local! { static PARSER: RefCell<Parser> = RefCell::new(Parser::new()); }
    PARSER.with_borrow_mut(|parser| {
        parser
            .set_language(&grammar.into())
            .map_err(|_| "incompatible Tree-sitter grammar")?;
        parser
            .parse(src, previous)
            .ok_or("Tree-sitter parse failed")
    })
}

fn extract_tree(
    language: &'static str,
    src: &[u8],
    tree: &Tree,
    extended: bool,
    bindings: Option<&mut Bindings>,
    reuse: Option<python::Reuse<'_>>,
) -> Result<Parsed, &'static str> {
    let root = tree.root_node();
    if extended && root.has_error() {
        return Err("Tree-sitter syntax error; not replacing indexed evidence");
    }
    let mut out = Parsed::default();
    if language == "python" {
        python::extract(root, src, extended, &mut out, bindings, reuse);
    } else {
        other::extract(root, src, language, extended, &mut out, bindings);
    }
    Ok(out)
}

#[test]
fn project_edits_match_clean_parses() {
    let cache = SyntaxCache::default();
    for (path, lang, source) in [
        ("a.py", "python", "def 한글():\r\n    return foo()\r\n"),
        ("a.py", "python", "def 한국():\r\n    return foo()\r\n"),
        (
            "a.py",
            "python",
            "def 한국():\r\n    return foo(\r\n        42)\r\n",
        ),
        ("a.py", "python", "def 한국():\r\n    return foo(42)\r\n"),
        (
            "a.py",
            "python",
            "from m import foo\r\ndef 한국():\r\n    return bar()\r\n",
        ),
        (
            "a.py",
            "python",
            "from m import foo\r\ndef 한국():\r\n    return foo()",
        ),
        ("a.py", "python", ""),
        ("a.py", "python", "def broken(:\n"),
        ("a.py", "python", "def ok(): pass\n"),
        ("b.js", "javascript", "function ok() { return f(); }"),
        ("a.py", "python", "def ok(): return foo()\n"),
        ("b.js", "javascript", "function ok() { return g(); }"),
    ] {
        let src = source.as_bytes();
        assert!(
            parse_edit(&cache, path.as_ref(), lang, src.to_vec(), false)
                == parse_project(lang, src)
        );
    }
    let large = format!("//{}\nfunction f() {{}}", "x".repeat(256 * 1024)).into_bytes();
    assert!(
        parse_edit(&cache, "b.js".as_ref(), "javascript", large.clone(), false)
            == parse_project("javascript", &large)
    );
    let entries = cache.0.lock().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, std::path::Path::new("a.py"));
}

#[test]
fn python_edits_preserve_scope_imports_and_statement_boundaries() {
    let cache = SyntaxCache::default();
    let head = format!(
        "from pkg import run as go\r\n#{}\r\n@decorator\r\nclass 도구:\r\n    def call(self, arg): return go(arg)\r\n",
        "x".repeat(40 * 1024)
    );
    let edit = |body: &str| {
        let src = body.as_bytes();
        let incremental = parse_edit(&cache, "a.py".as_ref(), "python", src.to_vec(), false);
        assert!(incremental == parse_project("python", src));
    };
    for name in ["first", "other", "third"] {
        edit(&format!(
            "{head}\r\ndef {name}(): return go(1)\r\nfrom pkg import run as go\r\n"
        ));
    }
    // Extend the previous class without changing the bytes of its first method.
    edit(&format!("{head}\r\n    def added(self): return go(2)\r\n"));
    edit(&format!("{head}\r\n    def added(self): return go(3)\r\n"));
    edit(&head.replace("arg", "go"));
    edit(&format!("{head}\r\ndef broken(:"));
    edit(&head);
}

#[test]
fn edit_cache_evicts_cold_files_by_count_and_source_bytes() {
    let cache = SyntaxCache::default();
    let edit = |i: usize, size: usize| {
        let path = format!("{i}.py");
        let src = format!("#{}\ndef f{i}(): pass\n", "x".repeat(size));
        let result = parse_edit(&cache, path.as_ref(), "python", src.into_bytes(), false).unwrap();
        assert_eq!(result.0.entities[0].name, format!("f{i}"));
    };
    for i in 0..32 {
        edit(i, 1);
    }
    edit(0, 2);
    edit(32, 1);
    {
        let entries = cache.0.lock().unwrap();
        assert_eq!(entries.len(), 32);
        assert_eq!(entries[0].path, std::path::Path::new("2.py"));
        assert_eq!(entries[30].path, std::path::Path::new("0.py"));
    }
    for i in 0..3 {
        edit(i, 200 * 1024);
    }
    let entries = cache.0.lock().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, std::path::Path::new("1.py"));
}

#[test]
fn initial_trees_use_only_spare_capacity_and_match_clean_edits() {
    let cache = SyntaxCache::default();
    let source = |name: &str| format!("#{}\ndef {name}(): return work()\n", "x".repeat(64 * 1024));
    for (path, name, initial) in [
        ("a.py", "active", false),
        ("c.py", "third", true),
        ("b.py", "second", true),
        ("d.py", "fourth", true),
    ] {
        let src = source(name);
        let parsed =
            parse_edit(&cache, path.as_ref(), "python", src.into_bytes(), initial).unwrap();
        assert_eq!(parsed.0.entities[0].name, name);
    }
    {
        let entries = cache.0.lock().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, std::path::Path::new("b.py"));
        assert_eq!(entries[1].path, std::path::Path::new("a.py"));
    }
    for (path, initial) in [("e.py", false), ("f.py", true)] {
        let src = format!("#{}\n", "x".repeat(240 * 1024));
        parse_edit(&cache, path.as_ref(), "python", src.into_bytes(), initial).unwrap();
    }
    {
        let entries = cache.0.lock().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, std::path::Path::new("b.py"));
        assert_eq!(entries[2].path, std::path::Path::new("e.py"));
    }
    let edited = source("renamed");
    let clean = parse_project("python", edited.as_bytes()).unwrap();
    assert!(
        parse_edit(
            &cache,
            "b.py".as_ref(),
            "python",
            edited.into_bytes(),
            false
        )
        .unwrap()
            == clean
    );
}

#[test]
fn first_edit_of_a_verified_snapshot_uses_live_text_and_rejects_errors() {
    let path = std::path::Path::new("worker.py");
    let head = format!(
        "class 작업:\r\n    #{}\r\n    def call(self): return old()\r\n",
        "x".repeat(40 * 1024)
    );
    let seed = format!("\u{feff}{head}");
    let connection = SyntaxCache::default();
    parse_edit(&connection, path, "python", head.as_bytes().to_vec(), true).unwrap();
    assert!(connection
        .verified_tree(path, head.replace("old", "stale").as_bytes())
        .is_none());
    assert!(connection
        .verified_tree("other.py".as_ref(), seed.as_bytes())
        .is_none());
    for src in [
        head.replace("old", "next"),
        head.replacen("작업", "도구", 1),
        format!("{head}    def extra(self): return new()\r\n"),
        format!("{head}\r\ndef standalone(): return old()\r\n"),
        "def broken(:".into(),
    ] {
        let clean = parse_project("python", src.as_bytes());
        let verified = connection.verified_tree(path, seed.as_bytes()).unwrap();
        for tree in [Some(verified), None] {
            let cache =
                SyntaxCache::seed(path.to_owned(), "python", seed.as_bytes().to_vec(), tree)
                    .unwrap();
            assert!(parse_edit(&cache, path, "python", src.as_bytes().to_vec(), false) == clean);
        }
    }
}

#[test]
fn dense_trees_respect_node_budget_without_losing_facts() {
    let cache = SyntaxCache::default();
    for (path, count, retained) in [
        ("a.py", MAX_CACHED_NODES / 3, "a.py"),
        ("b.py", MAX_CACHED_NODES / 3, "b.py"),
        ("c.py", MAX_CACHED_NODES / 2, "b.py"),
    ] {
        let src = format!(
            "values = [{}]\ndef f(): return run(values)\n",
            "0,".repeat(count)
        );
        let clean = parse_project("python", src.as_bytes()).unwrap();
        let parsed = parse_edit(&cache, path.as_ref(), "python", src.into_bytes(), false).unwrap();
        assert!(parsed == clean);
        let entries = cache.0.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, std::path::Path::new(retained));
    }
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
