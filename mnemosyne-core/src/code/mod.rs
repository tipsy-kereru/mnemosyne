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
const MAX_CACHED_SOURCE: usize = 256 * 1024;

pub(crate) enum CachedSource {
    Plain(Vec<u8>),
    Deflated(Box<[u8]>),
}

impl CachedSource {
    pub(crate) fn new(bytes: Vec<u8>) -> Option<Self> {
        if bytes.len() <= MAX_CACHED_SOURCE {
            return Some(Self::Plain(bytes));
        }
        let packed = miniz_oxide::deflate::compress_to_vec(&bytes, 1);
        (packed.len() <= MAX_CACHED_SOURCE).then(|| Self::Deflated(packed.into_boxed_slice()))
    }

    fn stored_len(&self) -> usize {
        match self {
            Self::Plain(bytes) => bytes.len(),
            Self::Deflated(bytes) => bytes.len(),
        }
    }

    fn decode(&self) -> std::borrow::Cow<'_, [u8]> {
        match self {
            Self::Plain(bytes) => std::borrow::Cow::Borrowed(bytes),
            Self::Deflated(bytes) => std::borrow::Cow::Owned(
                miniz_oxide::inflate::decompress_to_vec_with_limit(bytes, MAX_BYTES as usize)
                    .expect("only bounded local snapshots enter the syntax cache"),
            ),
        }
    }
}

struct ProjectTree {
    path: std::path::PathBuf,
    source: CachedSource,
    // Python trees over the node budget keep only their source and verified prefix.
    tree: Option<Tree>,
    prefix: Option<Box<python::Prefix>>,
    nodes: usize,
    initial: bool,
}

pub(crate) fn seed_size(bytes: usize) -> bool {
    (32 * 1024..=MAX_CACHED_SOURCE).contains(&bytes)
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
            .find(|entry| entry.path == path)
            .filter(|entry| entry.tree.is_some() && entry.source.decode().as_ref() == source)
            .and_then(|entry| entry.tree.clone())
    }

    pub(crate) fn seed(
        path: std::path::PathBuf,
        language: &'static str,
        source: CachedSource,
        verified: Option<Tree>,
    ) -> Option<Self> {
        let warm = verified.is_some() && language == "python";
        let bytes = source.decode();
        let tree = verified.or_else(|| syntax_tree(language, &bytes, None).ok())?;
        let nodes = tree.root_node().descendant_count();
        if nodes > MAX_CACHED_NODES || tree.root_node().has_error() {
            return None;
        }
        let prefix = if warm {
            python::Prefix::warm(tree.root_node(), &bytes)
        } else {
            None
        };
        drop(bytes);
        let entry = ProjectTree {
            path,
            source,
            tree: Some(tree),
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
    let edit = old.as_mut().map(|entry| {
        let edit = edit_range(&entry.source.decode(), &source);
        if let Some(tree) = &mut entry.tree {
            tree.edit(&edit);
        }
        edit.start_byte
    });
    let mut prefix = None;
    // Without an old tree, reparse only the statements after an unchanged prefix.
    let suffix = old
        .as_mut()
        .zip(edit)
        .filter(|(entry, _)| entry.tree.is_none())
        .and_then(|(entry, start)| {
            let p = entry.prefix.take().filter(|p| p.resumes(&source, start))?;
            let tree = syntax_suffix(&source, p.end())?;
            prefix = Some(p);
            Some(tree)
        });
    let partial = suffix.is_some();
    let tree = match suffix {
        Some(tree) => tree,
        None => syntax_tree(
            language,
            &source,
            old.as_ref().and_then(|entry| entry.tree.as_ref()),
        )?,
    };
    let nodes = tree.root_node().descendant_count();
    let keep = !partial && nodes <= MAX_CACHED_NODES;
    let reuse = old
        .as_mut()
        .zip(edit)
        .filter(|(_, start)| language == "python" && *start > python::MIN_PREFIX)
        .and_then(|(entry, start)| {
            if !partial {
                match &entry.tree {
                    Some(previous) if keep => {
                        prefix = entry
                            .prefix
                            .take()
                            .filter(|p| p.matches(previous, &tree, start));
                    }
                    // The next edit after this one can reuse a prefix captured here.
                    None => {}
                    Some(_) => return None,
                }
            }
            Some(python::Reuse::Edit(start, &mut prefix))
        });
    let previous_path = old.map(|entry| entry.path);
    let facts = project_facts(language, &source, &tree, reuse)?;
    if !keep && (initial || language != "python") {
        return Ok(facts);
    }
    let (tree, nodes) = if keep {
        (Some(tree), nodes)
    } else {
        // Charge retained facts against the same budget as syntax nodes.
        (None, prefix.as_ref().map_or(0, |p| p.items()))
    };
    let Some(source) = CachedSource::new(source) else {
        return Ok(facts);
    };
    // Drop evicted trees after unlocking: releasing a large tree walks its nodes.
    let mut evicted = Vec::new();
    let _old_seed;
    let mut entries = cache.0.lock().unwrap();
    // Keep the largest eligible source at the eviction end, independent of worker order.
    let seed = entries.front().filter(|e| initial && e.initial);
    if seed.is_some_and(|e| {
        e.source.stored_len() > source.stored_len()
            || (e.source.stored_len() == source.stored_len() && e.path.as_path() <= path)
    }) {
        return Ok(facts);
    }
    let replacing = usize::from(seed.is_some());
    let mut bytes = source.stored_len();
    let mut total_nodes = nodes;
    for entry in entries.iter().skip(replacing) {
        if initial && entry.path == path {
            return Ok(facts);
        }
        bytes += entry.source.stored_len();
        total_nodes += entry.nodes;
    }
    while entries.len() - replacing >= 32 || bytes > 512 * 1024 || total_nodes > MAX_CACHED_NODES {
        if initial {
            return Ok(facts);
        }
        let entry = entries.pop_front().unwrap();
        bytes -= entry.source.stored_len();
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
    PARSER.with_borrow_mut(|parser| {
        parser
            .set_language(&grammar.into())
            .map_err(|_| "incompatible Tree-sitter grammar")?;
        parser
            .parse(src, previous)
            .ok_or("Tree-sitter parse failed")
    })
}

thread_local! { static PARSER: RefCell<Parser> = RefCell::new(Parser::new()); }

// Positions stay absolute, so extraction can append to the prefix facts unchanged.
fn syntax_suffix(src: &[u8], from: usize) -> Option<Tree> {
    let range = tree_sitter::Range {
        start_byte: from,
        end_byte: src.len(),
        start_point: point(&src[..from]),
        end_point: point(src),
    };
    PARSER.with_borrow_mut(|parser| {
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .ok()?;
        parser.set_included_ranges(&[range]).ok()?;
        let tree = parser.parse(src, None);
        parser
            .set_included_ranges(&[])
            .expect("the whole document is always a valid range");
        tree.filter(|tree| !tree.root_node().has_error())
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
    let masked = if tree.root_node().has_error() {
        import_types_masked(language, src, tree)
    } else {
        None
    };
    let root = masked.as_ref().unwrap_or(tree).root_node();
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

// tree-sitter-typescript 0.23 rejects valid import types such as
// `f<typeof import("m")>()` and `import("m").T<U>` (upstream issue #367). Reparse
// with each one-line `import("m")` replaced by a same-length identifier, so rows and
// byte offsets still match `src`. Cleanly parsed dynamic imports on rows without a
// syntax error stay.
// shortcut: the masked type-only dependencies are not recorded; drop once the grammar is fixed.
fn import_types_masked(language: &'static str, src: &[u8], tree: &Tree) -> Option<Tree> {
    if !matches!(language, "typescript" | "tsx") {
        return None;
    }
    let mut dynamic = std::collections::HashSet::new();
    let mut error_rows = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            error_rows.push(node.start_position().row..=node.end_position().row);
        } else if node.kind() == "import" {
            let call = node.parent().filter(|p| p.kind() == "call_expression");
            // `typeof import("m")` is misread as a runtime `typeof` of the call.
            let typeof_ = call.and_then(|c| c.parent()).is_some_and(|p| {
                p.kind() == "unary_expression" && p.child(0).is_some_and(|o| o.kind() == "typeof")
            });
            if call.is_some_and(|c| {
                !typeof_ && !std::iter::successors(Some(c), |n| n.parent()).any(|n| n.is_error())
            }) {
                dynamic.insert(node.start_byte());
            }
        }
        if cursor.goto_first_child() || cursor.goto_next_sibling() {
            continue;
        }
        while cursor.goto_parent() {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
        }
        break;
    }
    let mut masked = src.to_vec();
    let mut changed = false;
    let (mut at, mut row, mut counted) = (0, 0, 0);
    while let Some(found) = src[at..].windows(6).position(|w| w == b"import") {
        let start = at + found;
        at = start + 6;
        row += src[counted..start].iter().filter(|&&b| b == b'\n').count();
        counted = start;
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        if start > 0 && (word(src[start - 1]) || src[start - 1] == b'.')
            || dynamic.contains(&start) && !error_rows.iter().any(|r| r.contains(&row))
        {
            continue;
        }
        let skip = |mut i: usize| {
            while src.get(i).is_some_and(|&b| b == b' ' || b == b'\t') {
                i += 1;
            }
            i
        };
        let open = skip(at);
        let quote = skip(open + 1);
        if src.get(open) != Some(&b'(') || !matches!(src.get(quote), Some(b'"' | b'\'')) {
            continue;
        }
        let mut i = quote + 1;
        while let Some(&b) = src.get(i) {
            match b {
                b'\\' => i += 2,
                b'\n' => break,
                b if b == src[quote] => break,
                _ => i += 1,
            }
        }
        let close = skip(i + 1);
        if src.get(i) != Some(&src[quote]) || src.get(close) != Some(&b')') {
            continue;
        }
        masked[start..=close].fill(b'_');
        changed = true;
        at = close + 1;
    }
    if !changed {
        return None;
    }
    let tree = syntax_tree(language, &masked, None).ok()?;
    (!tree.root_node().has_error()).then_some(tree)
}

#[test]
fn typescript_import_types_parse() {
    let src = "export async function load() {\n  const m = await importOriginal<typeof import(\"./api.js\")>();\n  const d = await import('./dyn.js');\n  return m;\n}\nexport type R = import(\"./r.js\").Result<\n  { ok: boolean }\n>;\nexport function after() { return load(); }\n";
    let parsed = parse("typescript", src.as_bytes(), true).unwrap();
    let names: Vec<_> = parsed
        .entities
        .iter()
        .map(|e| (e.name.as_str(), e.line_start))
        .collect();
    assert!(
        names.contains(&("load", 1)) && names.contains(&("after", 9)),
        "{names:?}"
    );
    // The cleanly parsed dynamic import is kept; masked import types are not imports.
    let imports: Vec<_> = parsed
        .imports
        .iter()
        .map(|i| i.module_path.as_str())
        .collect();
    assert_eq!(imports, ["./dyn.js"]);
    assert!(parse("typescript", b"function broken( {\n", true).is_err());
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
    let renamed = format!("//{}\nfunction renamed() {{}}", "x".repeat(256 * 1024)).into_bytes();
    assert!(
        parse_edit(
            &cache,
            "b.js".as_ref(),
            "javascript",
            renamed.clone(),
            false
        ) == parse_project("javascript", &renamed)
    );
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
            let cache = SyntaxCache::seed(
                path.to_owned(),
                "python",
                CachedSource::new(head.as_bytes().to_vec()).unwrap(),
                tree,
            )
            .unwrap();
            assert!(parse_edit(&cache, path, "python", src.as_bytes().to_vec(), false) == clean);
        }
    }
}

#[test]
fn large_edits_preserve_offsets_and_invalidate_changed_prefixes() {
    let path = std::path::Path::new("large.py");
    let cache = SyntaxCache::default();
    let source = format!(
        "def first(): return old()\r\n#{}\r\ndef last(): return first()\r\n",
        "한".repeat(180_000)
    );
    let edited = source.replace("last", "renamed");
    let changed = edited.replace("old()", "new()");
    for text in [&source, &edited, &changed] {
        assert!(
            parse_edit(&cache, path, "python", text.as_bytes().to_vec(), false)
                == parse_project("python", text.as_bytes())
        );
        assert!(cache.verified_tree(path, text.as_bytes()).is_some());
    }
    assert!(cache.verified_tree(path, source.as_bytes()).is_none());
    let broken = format!("{changed}def broken(:");
    assert!(parse_edit(&cache, path, "python", broken.into_bytes(), false).is_err());
    let short = b"def restored(): pass\n";
    assert!(
        parse_edit(&cache, path, "python", short.to_vec(), false) == parse_project("python", short)
    );
}

#[test]
fn incompressible_source_does_not_displace_a_cached_edit() {
    let cache = SyntaxCache::default();
    let path = std::path::Path::new("small.py");
    let small = b"def f(): pass\n";
    parse_edit(&cache, path, "python", small.to_vec(), false).unwrap();
    let mut state = 17u32;
    let mut bytes = vec![b'#'];
    bytes.extend((0..512 * 1024).map(|_| {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        b' ' + ((state >> 24) % 95) as u8
    }));
    bytes.extend_from_slice(b"\ndef result(): pass\n");
    let large = std::path::Path::new("large.py");
    let facts = parse_edit(&cache, large, "python", bytes.clone(), false).unwrap();
    assert_eq!(facts.0.entities[0].name, "result");
    assert!(cache.verified_tree(large, &bytes).is_none());
    assert!(cache.verified_tree(path, small).is_some());
}

#[test]
fn repeated_edits_move_a_warm_prefix_to_the_edit() {
    let body: String = (0..2500)
        .map(|i| format!("import m{}\ndef f{i}(): return g{i}()\n", i % 7))
        .collect();
    let path = std::path::Path::new("warm.py");
    let first = body.clone() + "def tail(): return 1\n";
    let tree = syntax_tree("python", first.as_bytes(), None).unwrap();
    let source = CachedSource::new(first.into_bytes()).unwrap();
    let cache = SyntaxCache::seed(path.to_owned(), "python", source, Some(tree)).unwrap();
    let prefix = |cache: &SyntaxCache| cache.0.lock().unwrap()[0].prefix.as_ref().unwrap().end();
    assert!(prefix(&cache) < 2 * python::MIN_PREFIX);
    for n in 2..5 {
        let src = body.clone() + &format!("def tail(): return {n}\n");
        let edited = parse_edit(&cache, path, "python", src.clone().into_bytes(), false).unwrap();
        assert!(edited == parse_project("python", src.as_bytes()).unwrap());
    }
    assert_eq!(prefix(&cache), body.len() - 1);
}

#[test]
fn dense_python_edits_reparse_after_a_prefix_only_when_independent() {
    let funcs: String = (0..3000)
        .map(|i| format!("def f{i}(v, k=1): return g(v * k)\n"))
        .collect();
    let path = std::path::Path::new("dense.py");
    let check = |cache: &SyntaxCache, src: String| {
        let edited = parse_edit(cache, path, "python", src.clone().into_bytes(), false).unwrap();
        assert!(edited == parse_project("python", src.as_bytes()).unwrap());
    };
    let partial = |cache: &SyntaxCache| {
        let entries = cache.0.lock().unwrap();
        entries[0].tree.is_none() && entries[0].prefix.is_some()
    };
    let cache = SyntaxCache::default();
    let base = funcs.clone() + "class Tail:\n    a = 1\n";
    check(&cache, base.clone() + "def a(): return h()\n");
    check(&cache, base.clone() + "def a(): return h(1)\n");
    assert!(partial(&cache));
    let next = base.clone() + "def a(): return h(2)\n\n@dec\ndef b(): pass\n";
    let end = cache.0.lock().unwrap()[0].prefix.as_ref().unwrap().end();
    assert_eq!(end, base.len() - 1);
    assert!(syntax_suffix(next.as_bytes(), end).is_some());
    check(&cache, next);
    // An indented line extends the class, so the old prefix boundary no longer holds.
    check(&cache, base.clone() + "    b = 2\ndef a(): return h(2)\n");
    check(&cache, base + "    b = 2\ndef a(): return h(3)\n");
    assert!(partial(&cache));

    let cache = SyntaxCache::default();
    let base = funcs + "if ready:\n    x = 1\n# note\n";
    check(&cache, base.clone() + "def a(): pass\n");
    check(&cache, base.clone() + "def a(): return 1\n");
    check(&cache, base + "else:\n    x = 2\ndef a(): return 1\n");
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
        let trees: Vec<_> = entries.iter().filter(|e| e.tree.is_some()).collect();
        assert_eq!(trees.len(), 1);
        assert_eq!(trees[0].path, std::path::Path::new(retained));
        // An oversized tree leaves only its source for the next edit.
        assert!(entries
            .iter()
            .all(|e| e.tree.is_some() || e.path == std::path::Path::new(path)));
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
